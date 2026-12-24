//! Which of an agent's permission requests the bridge allows by itself.

use super::*;

/// Whether the space's setting allows a permission request without a
/// person.
pub fn auto_allowed(policy: AutoAllow, params: &Value) -> bool {
    match policy {
        AutoAllow::Ask => false,
        AutoAllow::All => true,
        AutoAllow::Ssh => {
            let call = &params["toolCall"];
            call["kind"] == "execute"
                && command_of(&call["rawInput"])
                    .or_else(|| call["title"].as_str().map(str::to_string))
                    .is_some_and(|c| only_ssh(&c))
        }
    }
}

/// Words of a shell command line, or the operators between them.
#[derive(Debug, PartialEq)]
pub(super) enum Tok {
    /// A word, and whether the shell here would expand it (a `$`, a
    /// pattern or `~` outside single quotes): what it becomes is unknown.
    Word(String, bool),
    /// | || && ; or a new line: another command follows.
    Then,
    /// A redirection that is fine: to /dev/null, or of one output to
    /// another (2>&1).
    Quiet,
    /// A redirection to or from a file here.
    File(String),
}

/// Splits a command line the way a POSIX shell would, as far as it is
/// needed to tell what runs here. None for anything that would run
/// something here besides its commands, or that it cannot follow:
/// command substitution, subshells, background jobs, here-documents,
/// `${...}`.
pub(super) fn shell_words(line: &str) -> Option<Vec<Tok>> {
    let c: Vec<char> = line.chars().collect();
    let mut out = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut risky = false;
    let mut i = 0;
    let push = |out: &mut Vec<Tok>, word: &mut String, in_word: &mut bool, risky: &mut bool| {
        if *in_word {
            out.push(Tok::Word(std::mem::take(word), *risky));
            *in_word = false;
        }
        *risky = false;
    };
    while i < c.len() {
        let ch = c[i];
        match ch {
            '\'' => {
                let end = c[i + 1..].iter().position(|&x| x == '\'')?;
                word.extend(&c[i + 1..i + 1 + end]);
                in_word = true;
                i += end + 2;
                continue;
            }
            '"' => {
                i += 1;
                loop {
                    let x = *c.get(i)?;
                    match x {
                        '"' => break,
                        '`' => return None,
                        '$' if matches!(c.get(i + 1), Some('(') | Some('{')) => return None,
                        '$' => {
                            risky = true;
                            word.push(x);
                        }
                        '\\' => {
                            word.push(*c.get(i + 1)?);
                            i += 1;
                        }
                        _ => word.push(x),
                    }
                    i += 1;
                }
                in_word = true;
            }
            '\\' => {
                let x = *c.get(i + 1)?;
                if x != '\n' {
                    word.push(x);
                    in_word = true;
                }
                i += 1;
            }
            '`' | '(' | ')' => return None,
            '$' if matches!(c.get(i + 1), Some('(') | Some('{')) => return None,
            ' ' | '\t' => push(&mut out, &mut word, &mut in_word, &mut risky),
            '\n' | ';' => {
                push(&mut out, &mut word, &mut in_word, &mut risky);
                out.push(Tok::Then);
            }
            '|' => {
                push(&mut out, &mut word, &mut in_word, &mut risky);
                if c.get(i + 1) == Some(&'&') {
                    return None;
                }
                if c.get(i + 1) == Some(&'|') {
                    i += 1;
                }
                out.push(Tok::Then);
            }
            '&' => {
                if c.get(i + 1) != Some(&'&') {
                    return None;
                }
                push(&mut out, &mut word, &mut in_word, &mut risky);
                out.push(Tok::Then);
                i += 1;
            }
            '>' | '<' => {
                // A number right before it names the descriptor (2>).
                if in_word && word.chars().all(|d| d.is_ascii_digit()) {
                    word.clear();
                    in_word = false;
                }
                push(&mut out, &mut word, &mut in_word, &mut risky);
                let mut j = i + 1;
                if ch == '<' && matches!(c.get(j), Some('<') | Some('>')) {
                    return None;
                }
                if ch == '>' && matches!(c.get(j), Some('>') | Some('|')) {
                    j += 1;
                }
                if c.get(j) == Some(&'&') {
                    // 2>&1: one output into another.
                    j += 1;
                    let start = j;
                    while c.get(j).is_some_and(|d| d.is_ascii_digit() || *d == '-') {
                        j += 1;
                    }
                    if j == start {
                        return None;
                    }
                    out.push(Tok::Quiet);
                    i = j;
                    continue;
                }
                while matches!(c.get(j), Some(' ') | Some('\t')) {
                    j += 1;
                }
                // The file: a plain word.
                let start = j;
                while c
                    .get(j)
                    .is_some_and(|x| !matches!(x, ' ' | '\t' | '\n' | ';' | '|' | '&' | '<' | '>'))
                {
                    if matches!(c[j], '\'' | '"' | '\\' | '$' | '`' | '(' | ')') {
                        return None;
                    }
                    j += 1;
                }
                if j == start {
                    return None;
                }
                let target: String = c[start..j].iter().collect();
                out.push(if target == "/dev/null" {
                    Tok::Quiet
                } else {
                    Tok::File(target)
                });
                i = j;
                continue;
            }
            _ => {
                if matches!(ch, '$' | '*' | '?' | '[' | '{' | '~') {
                    risky = true;
                }
                word.push(ch);
                in_word = true;
            }
        }
        i += 1;
    }
    push(&mut out, &mut word, &mut in_word, &mut risky);
    Some(out)
}

/// A file here a command may read or write: in /tmp (where a space keeps
/// its copies), nowhere else (not its settings, keys or sign-in).
pub(super) fn local_ok(path: &str) -> bool {
    path.starts_with("/tmp/") && !path.split('/').any(|p| p == "..")
}

/// ssh -o and scp -o settings that change nothing but timing and noise.
pub(super) const SAFE_OPTIONS: &[&str] = &[
    "connecttimeout",
    "serveraliveinterval",
    "serveralivecountmax",
    "connectionattempts",
    "loglevel",
    "batchmode",
];

pub(super) fn safe_option(kv: &str) -> bool {
    let k = kv
        .split(['=', ' '])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    SAFE_OPTIONS.contains(&k.as_str())
}

/// One ssh or scp command (its words, and whether each is expanded
/// here): plain options only, a host that names no other user, and for
/// scp, local files in /tmp alone. ssh also reads options right after the
/// host, so those count too, and so does the word that starts the
/// command for the machine: none of them may be expanded here.
pub(super) fn ssh_ok(words: &[(String, bool)]) -> bool {
    let Some(((prog, _), rest)) = words.split_first() else {
        return false;
    };
    let scp = match prog.as_str() {
        "ssh" => false,
        "scp" => true,
        _ => return false,
    };
    // Flags without a value, and those taking one.
    let (flags, valued): (&str, &str) = if scp {
        ("rpqC346", "Po")
    } else {
        ("nTtqvC46", "po")
    };
    let mut i = 0;
    let mut operands: Vec<&str> = Vec::new();
    while i < rest.len() {
        let (w, risky) = &rest[i];
        if *risky {
            return false;
        }
        if let Some(f) = w.strip_prefix('-').filter(|f| !f.is_empty()) {
            let mut chars = f.chars();
            let mut ok = true;
            while let Some(x) = chars.next() {
                if flags.contains(x) {
                    continue;
                }
                if valued.contains(x) {
                    let attached: String = chars.collect();
                    let value = if attached.is_empty() {
                        i += 1;
                        match rest.get(i) {
                            Some((v, false)) => v.clone(),
                            _ => return false,
                        }
                    } else {
                        attached
                    };
                    ok = if x == 'o' {
                        safe_option(&value)
                    } else {
                        value.chars().all(|d| d.is_ascii_digit())
                    };
                    break;
                }
                ok = false;
                break;
            }
            if !ok {
                return false;
            }
            i += 1;
            continue;
        }
        operands.push(w);
        i += 1;
        // ssh: the host, then the command for the machine, as it is.
        if !scp && operands.len() == 2 {
            break;
        }
    }
    let host_ok = |h: &str| !h.is_empty() && !h.contains('@');
    if scp {
        operands.len() >= 2
            && operands.iter().all(|o| match o.split_once(':') {
                Some((h, _)) if !h.contains('/') => host_ok(h),
                _ => local_ok(o),
            })
    } else {
        operands.first().copied().is_some_and(host_ok)
    }
}

/// Whether a command line is only ssh and scp to the space's machines
/// (joined by pipes, && and the like): nothing that runs here, and no
/// file here outside /tmp. What runs on a machine is then up to the
/// access the space has there.
pub fn only_ssh(line: &str) -> bool {
    let Some(toks) = shell_words(line) else {
        return false;
    };
    let mut cmds: Vec<Vec<(String, bool)>> = vec![Vec::new()];
    for t in toks {
        match t {
            Tok::Word(w, risky) => cmds.last_mut().expect("one").push((w, risky)),
            Tok::Then => cmds.push(Vec::new()),
            Tok::Quiet => {}
            Tok::File(f) => {
                if !local_ok(&f) {
                    return false;
                }
            }
        }
    }
    cmds.retain(|c| !c.is_empty());
    !cmds.is_empty() && cmds.iter().all(|c| ssh_ok(c))
}
