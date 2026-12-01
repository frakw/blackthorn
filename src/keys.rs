//! SSH keys: one key pair per host, kept by root, handed to spaces only
//! through their ssh-agent.

use crate::paths;
use anyhow::{bail, Context, Result};
use std::io::Write;
use std::net::IpAddr;
use std::path::Path;
use std::process::{Command, Stdio};

pub fn generate(host: &str) -> Result<()> {
    keygen(
        &paths::key_file(host),
        &format!("blackthorn@{}:{host}", crate::sys::hostname()),
    )
}

/// A space's own keys for one of its machines: the user (and root) login
/// there (`id`: the machine's key id) and its read-only one (the same on
/// every machine: it reads only).
pub fn generate_space(key: &str, id: &str) -> Result<()> {
    crate::sys::mkdir(Path::new(paths::SPACE_KEYS_DIR), 0o700)?;
    let hub = crate::sys::hostname();
    keygen(
        &paths::space_key_file(key, id),
        &format!("blackthorn@{hub}:space-{key}"),
    )?;
    keygen(
        &paths::space_ro_key_file(key),
        &format!("blackthorn@{hub}:space-{key}:readonly"),
    )
}

/// Removes a space's keys: all of them, or (`id`) one machine's.
pub fn remove_space(key: &str, id: Option<&str>) -> Result<()> {
    let mut files = Vec::new();
    match id {
        Some(id) => files.push(paths::space_key_file(key, id)),
        None => {
            files.push(paths::space_key_file(key, ""));
            files.push(paths::space_ro_key_file(key));
            let prefix = format!("{key}.");
            if let Ok(dir) = std::fs::read_dir(paths::SPACE_KEYS_DIR) {
                for e in dir.flatten() {
                    let n = e.file_name().to_string_lossy().to_string();
                    let id = n.strip_prefix(&prefix).unwrap_or("");
                    if !id.is_empty() && id.len() == 8 && id.bytes().all(|b| b.is_ascii_hexdigit())
                    {
                        files.push(e.path());
                    }
                }
            }
        }
    }
    for p in files {
        let public = std::path::PathBuf::from(format!("{}.pub", p.display()));
        for f in [p.clone(), public] {
            match std::fs::remove_file(&f) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e).with_context(|| format!("removing {}", f.display())),
            }
        }
    }
    Ok(())
}

/// The public half of a key file.
pub fn public_of(file: &Path) -> Result<String> {
    let mut p = file.as_os_str().to_owned();
    p.push(".pub");
    read_public(Path::new(&p))
}

fn keygen(key: &Path, comment: &str) -> Result<()> {
    if key.exists() {
        return Ok(());
    }
    crate::sys::run(
        "ssh-keygen",
        &[
            "-q",
            "-t",
            "ed25519",
            "-N",
            "",
            "-C",
            comment,
            "-f",
            key.to_str().context("key path")?,
        ],
    )
}

pub fn remove(host: &str) -> Result<()> {
    for p in [
        paths::key_file(host),
        paths::pubkey_file(host),
        paths::ro_key_file(host),
        paths::ro_pubkey_file(host),
    ] {
        match std::fs::remove_file(&p) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("removing {}", p.display())),
        }
    }
    Ok(())
}

pub fn public_key(host: &str) -> Result<String> {
    read_public(&paths::pubkey_file(host))
}

fn read_public(p: &Path) -> Result<String> {
    Ok(std::fs::read_to_string(p)
        .with_context(|| format!("reading {}", p.display()))?
        .trim()
        .to_string())
}

/// The line to put in the remote user's ~/.ssh/authorized_keys. `restrict`
/// turns off port, agent and X11 forwarding and pty allocation for this key;
/// `from` limits it to the hub's addresses, so a copy is useless elsewhere.
pub fn authorized_keys_line(host: &str, from: &[IpAddr]) -> Result<String> {
    Ok(key_line(&public_key(host)?, from))
}

pub fn key_line(public_key: &str, from: &[IpAddr]) -> String {
    if from.is_empty() {
        format!("restrict {public_key}")
    } else {
        let list: Vec<String> = from.iter().map(|a| a.to_string()).collect();
        format!("from=\"{}\",restrict {public_key}", list.join(","))
    }
}

/// The same, with blackthorn's logger as forced command: the machine
/// records every command run with this key (see `remote::LOGGER`).
pub fn logged_key_line(public_key: &str, from: &[IpAddr]) -> String {
    let line = key_line(public_key, from);
    let (opts, key) = line.split_once(' ').expect("options, then the key");
    format!("{opts},command=\"{}\" {key}", paths::REMOTE_LOGGER)
}

/// The host's public keys as "<type> <base64>", fetched with ssh-keyscan.
pub fn scan(addr: IpAddr, port: u16) -> Result<Vec<String>> {
    let out = Command::new("ssh-keyscan")
        .args([
            "-T",
            "10",
            "-p",
            &port.to_string(),
            "-t",
            "ed25519,ecdsa,rsa",
        ])
        .arg(addr.to_string())
        .stdin(Stdio::null())
        .output()
        .context("running ssh-keyscan")?;
    let keys = parse_keyscan(&String::from_utf8_lossy(&out.stdout));
    if keys.is_empty() {
        let why = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let said = String::from_utf8_lossy(&out.stdout);
        bail!(
            "could not read the SSH host keys of {addr} port {port}: {}",
            if !why.is_empty() {
                why
            } else if said.lines().any(|l| l.starts_with('#')) {
                "its SSH server answered but offered no ed25519, ecdsa or rsa key".into()
            } else {
                "no answer within 10 seconds. Check from the hub that the port is \
                 open to it (nc -vz ADDRESS PORT): the machine's firewall, or \
                 tailnet access rules, may let other devices in but not the hub"
                    .into()
            }
        );
    }
    Ok(keys)
}

pub fn parse_keyscan(text: &str) -> Vec<String> {
    let mut keys: Vec<String> = text
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            let _host = f.next()?;
            let kind = f.next()?;
            let b64 = f.next()?;
            Some(format!("{kind} {b64}"))
        })
        .collect();
    keys.sort();
    keys.dedup();
    keys
}

/// "SHA256:... (ED25519)" for each host key, for you to compare with the
/// fingerprints the remote host prints (ssh-keygen -lf /etc/ssh/ssh_host_*.pub).
pub fn fingerprints(host_keys: &[String]) -> Result<Vec<String>> {
    let mut child = Command::new("ssh-keygen")
        .args(["-l", "-f", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("running ssh-keygen")?;
    {
        let mut stdin = child.stdin.take().expect("piped");
        for k in host_keys {
            writeln!(stdin, "{k}")?;
        }
    }
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!(
            "ssh-keygen -l failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            // "256 SHA256:abc no comment (ED25519)"
            let mut f = l.split_whitespace();
            let _bits = f.next()?;
            let fp = f.next()?;
            let kind = l.rsplit(' ').next()?;
            Some(format!("{fp} {kind}"))
        })
        .collect())
}

/// Replaces everything in a space's agent with these keys. Does nothing
/// if the agent is not running.
pub fn sync_agent(key: &str, files: &[std::path::PathBuf]) -> Result<()> {
    let sock = paths::agent_socket(key);
    if !sock.exists() && !paths::agent_bind_socket(key).exists() {
        return Ok(());
    }
    if !check_socket(key)? {
        return Ok(());
    }
    ssh_add(&sock, &["-D"]).or_else(|e| {
        // "The agent has no identities" is not an error worth stopping for.
        if e.to_string().contains("no identities") {
            Ok(())
        } else {
            Err(e)
        }
    })?;
    for file in files {
        if file.exists() {
            ssh_add(&sock, &[file.to_str().context("key path")?])?;
        }
    }
    Ok(())
}

/// Before root hands an agent keys: its socket is in root's folder, and
/// is the agent unit's own ssh-agent's. The space's user owns that
/// ssh-agent (and the folder it makes its socket in) and could otherwise
/// stop it and listen there itself, to be handed the private keys.
/// False: the agent is not running (its old socket, left when it stopped,
/// is removed).
fn check_socket(key: &str) -> Result<bool> {
    use std::os::unix::fs::{FileTypeExt, OpenOptionsExt, PermissionsExt};
    let sock = paths::agent_socket(key);
    let dir = sock.parent().expect("the socket has a folder");
    let gid = crate::sys::lookup_user(&paths::unix_user(key))
        .with_context(|| format!("the user of agent {key} is missing"))?
        .gid;
    // The folder: root's (before v0.21.1 it was the space user's). Its
    // own folder, /run/blackthorn-agent, is root's: what is opened here is
    // the folder, not a link the space put in its place.
    let d = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(dir)
        .with_context(|| format!("opening {}", dir.display()))?;
    std::os::unix::fs::fchown(&d, Some(0), Some(gid))?;
    d.set_permissions(std::fs::Permissions::from_mode(0o750))?;
    // A socket ssh-agent has just made: moved in. bind/ is the space's, so
    // what is moved may be anything; it is checked below.
    let bind = paths::agent_bind_socket(key);
    if std::fs::symlink_metadata(&bind).is_ok() {
        if std::fs::symlink_metadata(&sock).is_ok_and(|m| m.is_dir()) {
            std::fs::remove_dir_all(&sock)?;
        }
        // It replaces the old socket at once. Not there any more: the tick
        // and the unit's start moved it at the same time.
        match std::fs::rename(&bind, &sock) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(e)
                    .with_context(|| format!("moving {} to {}", bind.display(), sock.display()))
            }
            _ => {}
        }
    }
    // Only root changes the folder now, so what is checked is what ssh-add
    // will talk to: a socket (not a link to one the space may swap) whose
    // listener is the unit's main process.
    let is_socket = std::fs::symlink_metadata(&sock).is_ok_and(|m| m.file_type().is_socket());
    let main: i32 = crate::sys::output(
        "systemctl",
        &["show", "-p", "MainPID", "--value", &paths::agent_unit(key)],
    )?
    .trim()
    .parse()
    .unwrap_or(0);
    if main <= 0 {
        let _ = std::fs::remove_file(&sock);
        return Ok(false);
    }
    let peer = std::os::unix::net::UnixStream::connect(&sock)
        .ok()
        .and_then(|c| crate::sys::peer_cred(&c).ok())
        .map(|c| c.pid);
    if !is_socket || peer != Some(main) {
        let _ = std::fs::remove_file(&sock);
        bail!(
            "{} is not the ssh-agent of its unit (pid {main}, but {}); not handing it keys",
            sock.display(),
            peer.map_or("nothing listens there".into(), |p| format!(
                "pid {p} listens there"
            ))
        );
    }
    Ok(true)
}

fn ssh_add(sock: &Path, args: &[&str]) -> Result<()> {
    let out = Command::new("ssh-add")
        .args(args)
        .env("SSH_AUTH_SOCK", sock)
        .stdin(Stdio::null())
        .output()
        .context("running ssh-add")?;
    if !out.status.success() {
        bail!(
            "ssh-add {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// Waits for an agent socket to appear (the agent unit's ExecStartPost runs
/// right after ssh-agent is started).
pub fn wait_for_socket(key: &str) -> Result<()> {
    let sock = paths::agent_bind_socket(key);
    for _ in 0..50 {
        if sock.exists() {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    bail!("ssh-agent socket {} did not appear", sock.display())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_lines() {
        assert_eq!(
            key_line("ssh-ed25519 AAAA c", &[]),
            "restrict ssh-ed25519 AAAA c"
        );
        let from = ["100.64.0.10".parse().unwrap(), "fd7a::a".parse().unwrap()];
        assert_eq!(
            key_line("ssh-ed25519 AAAA c", &from),
            "from=\"100.64.0.10,fd7a::a\",restrict ssh-ed25519 AAAA c"
        );
        assert_eq!(
            logged_key_line("ssh-ed25519 AAAA c", &from[..1]),
            "from=\"100.64.0.10\",restrict,command=\"/usr/local/libexec/blackthorn-ssh\" ssh-ed25519 AAAA c"
        );
    }

    #[test]
    fn keyscan_output() {
        let text = "# 100.80.0.3:22 SSH-2.0-OpenSSH_9.2\n\
                    100.80.0.3 ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAA\n\
                    [100.80.0.3]:2222 ecdsa-sha2-nistp256 AAAAE2Vj\n\
                    100.80.0.3 ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAA\n";
        assert_eq!(
            parse_keyscan(text),
            vec![
                "ecdsa-sha2-nistp256 AAAAE2Vj".to_string(),
                "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAA".to_string()
            ]
        );
    }
}
