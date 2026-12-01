//! What blackthorn sets up on a managed machine, and how root on the hub
//! logs in to it (for `host check` and `host readonly`; spaces log in
//! through their own ssh-agent instead).
//!
//! `thorn host readonly NAME` gives a machine a second login that may only
//! look: an unprivileged user (default "blackthorn") in the groups that read
//! logs, with sudo for a short list of read-only Docker commands. Both of
//! blackthorn's keys there get a forced command that records every command
//! before running it, in a file only root reads or writes
//! (`/var/log/blackthorn/commands.log`): a space can neither erase what it
//! ran nor read what other spaces ran (the admin login is root and could).

use crate::state::Host;
use anyhow::{bail, Context, Result};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// The forced command: records, then runs what was asked. SSH puts the
/// requested command in SSH_ORIGINAL_COMMAND; sftp arrives as the subsystem's
/// program; no command is an interactive shell. Not in the system log: every
/// space's login reads that (for the logs of the machine's services).
pub const LOGGER: &str = r#"#!/bin/sh
# Installed by blackthorn (thorn host setup). Every SSH session with a
# blackthorn key runs this first: it records the command, with who ran it,
# in /var/log/blackthorn/commands.log (root's alone), then runs it.
c=${SSH_ORIGINAL_COMMAND:-}
line="from ${SSH_CLIENT%% *}: ${c:-(interactive shell)}"
if [ "$(id -u)" = 0 ]; then
  printf '%s\n' "$line" | /usr/local/libexec/blackthorn-record
else
  printf '%s\n' "$line" | sudo -n /usr/local/libexec/blackthorn-record
fi 2>/dev/null || logger -t blackthorn -p auth.notice -- "$(id -un): a command could not be recorded" 2>/dev/null || true
# A user's own services and rootless Docker (thorn host setup).
r="/run/user/$(id -u)"
[ -d "$r" ] && export XDG_RUNTIME_DIR="$r"
[ -S "$r/docker.sock" ] && export DOCKER_HOST="unix://$r/docker.sock"
case $c in
  '') exec "${SHELL:-/bin/sh}" -l ;;
  internal-sftp | */sftp-server)
    for p in /usr/lib/openssh/sftp-server /usr/libexec/openssh/sftp-server /usr/lib/ssh/sftp-server /usr/libexec/sftp-server; do
      [ -x "$p" ] && exec "$p"
    done
    echo "blackthorn: no sftp-server on this machine" >&2
    exit 1 ;;
esac
exec "${SHELL:-/bin/sh}" -c "$c"
"#;

/// What the forced command runs (through sudo, for any login) to record a
/// command: the text on standard input; who ran it is sudo's word
/// (SUDO_USER), not the text's. Four files of up to 16 MB. With `--mine`:
/// the last commands of the caller's space (both its logins), so its chats
/// see what each other ran there, and no other space's.
pub const RECORD: &str = r#"#!/bin/sh
# Installed by blackthorn (thorn host setup). Records a command run with one
# of blackthorn's keys in /var/log/blackthorn/commands.log, which only root
# reads: spaces do not see what other spaces ran. Any login may run it
# through sudo; the text comes on standard input, and who ran it is sudo's
# word, not the text's.
#   sudo -n /usr/local/libexec/blackthorn-record --mine
# lists the last 100 commands of your own space here.
set -u
umask 077
[ "$(id -u)" = 0 ] || exit 1
who=${SUDO_USER:-$(id -un)}
d=/var/log/blackthorn
f=$d/commands.log
mkdir -p "$d" && chmod 700 "$d" || exit 1
if [ "${1:-}" = --mine ]; then
  me=${who%-ro}
  cat "$f.1" "$f" 2>/dev/null | awk -v a="$me" -v b="$me-ro" '$2 == a || $2 == b' | tail -n 100
  exit 0
fi
text=$(head -c 2048 | tr '[:cntrl:]' ' ')
if [ -f "$f" ] && [ "$(wc -c <"$f")" -gt 16000000 ]; then
  mv -f "$f.2" "$f.3" 2>/dev/null
  mv -f "$f.1" "$f.2" 2>/dev/null
  mv -f "$f" "$f.1"
fi
printf '%s %s %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$who" "$text" >>"$f"
"#;

/// Where a machine keeps what blackthorn's logins ran, root's alone:
/// commands.log (each SSH command) and sudo.log (what spaces ran with sudo).
pub const LOG_DIR: &str = "/var/log/blackthorn";

/// The Docker commands the read-only login may run with sudo. Each only
/// reads. Left out on purpose, because they amount to root or reveal
/// secrets: exec, run, cp, inspect (environment variables hold passwords),
/// top (it hands its words to ps on the host: `top C auxe` lists the
/// environment too), compose, and the docker group itself.
pub const DOCKER_READ: &[&str] = &[
    "ps",
    "ps *",
    "logs *",
    "stats --no-stream",
    "stats --no-stream *",
    "images",
    "images *",
    "system df",
    "system df *",
];

/// Root on the hub logging in to a machine with one of its keys, outside
/// any space (the space firewall does not apply to root). `input` goes to
/// the command's standard input.
pub fn ssh(
    name: &str,
    h: &Host,
    key: &Path,
    user: &str,
    command: &str,
    input: Option<&str>,
) -> Result<Output> {
    let known = known_hosts(name, h)?;
    let child = ssh_command(name, h, key, user, &known)
        .arg(command)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let out = finish(child, input);
    let _ = std::fs::remove_file(&known);
    out
}

/// The same with a certificate of the caller's (and nothing else).
pub fn ssh_with(
    name: &str,
    h: &Host,
    key: &Path,
    cert: Option<&Path>,
    user: &str,
    command: &str,
    input: Option<&str>,
) -> Result<Output> {
    let known = known_hosts(name, h)?;
    let child = ssh_command_with(name, h, key, cert, user, &known)
        .arg(command)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let out = finish(child, input);
    let _ = std::fs::remove_file(&known);
    out
}

/// A known_hosts file with the machine's recorded keys, of its own for
/// each connection (several may be open at once). Remove it afterwards.
pub fn known_hosts(name: &str, h: &Host) -> Result<PathBuf> {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let known = PathBuf::from(format!(
        "/run/blackthorn-ssh-{name}-{}-{n}.known_hosts",
        std::process::id()
    ));
    let lines: String = h
        .host_keys
        .iter()
        .map(|k| format!("blackthorn-{name} {k}\n"))
        .collect();
    crate::sys::write_file(&known, &lines, 0o600, None)?;
    Ok(known)
}

/// ssh to the machine with one of root's keys, without the command yet.
/// The management key goes with its certificate, where the machine takes
/// blackthorn's (the key alone is tried after it).
pub fn ssh_command(name: &str, h: &Host, key: &Path, user: &str, known: &Path) -> Command {
    let cert = if key == crate::paths::key_file(name) {
        let cfg =
            crate::config::Config::load(Path::new(crate::paths::CONFIG_FILE)).unwrap_or_default();
        crate::ca::manage_cert(&cfg, name, h)
    } else {
        None
    };
    ssh_command_with(name, h, key, cert.as_deref(), user, known)
}

pub fn ssh_command_with(
    name: &str,
    h: &Host,
    key: &Path,
    cert: Option<&Path>,
    user: &str,
    known: &Path,
) -> Command {
    let mut c = Command::new("ssh");
    c.args([
        "-F",
        "/dev/null",
        "-o",
        "BatchMode=yes",
        "-o",
        "IdentitiesOnly=yes",
        "-o",
        "IdentityAgent=none",
    ])
    .args(["-o", "StrictHostKeyChecking=yes", "-o", "ConnectTimeout=10"])
    .args([
        "-o",
        "ServerAliveInterval=15",
        "-o",
        "ServerAliveCountMax=3",
    ])
    .arg("-o")
    .arg(format!("UserKnownHostsFile={}", known.display()))
    .arg("-o")
    .arg(format!("HostKeyAlias=blackthorn-{name}"))
    .arg("-i")
    .arg(key);
    if let Some(cert) = cert {
        c.arg("-o")
            .arg(format!("CertificateFile={}", cert.display()));
    }
    c.args(["-p", &h.port.to_string()])
        .arg(format!("{user}@{}", h.address));
    c
}

/// How long root on the hub waits for a machine: a command, and a script
/// (a setup may install packages). A machine that never ends a session
/// (one taken over, or with logins stuck) must not hold up the tick.
const COMMAND_SECS: u64 = 60;
const SCRIPT_SECS: u64 = 900;
/// The most kept of what it writes, each of output and errors.
const OUTPUT_MAX: u64 = 4 << 20;

fn finish(child: std::io::Result<std::process::Child>, input: Option<&str>) -> Result<Output> {
    let secs = if input.is_some() {
        SCRIPT_SECS
    } else {
        COMMAND_SECS
    };
    finish_within(child, input, std::time::Duration::from_secs(secs))
}

/// Waits for ssh at most `limit`, keeping at most OUTPUT_MAX of each of
/// its outputs (the rest is read and dropped, so it is not held up).
fn finish_within(
    child: std::io::Result<std::process::Child>,
    input: Option<&str>,
    limit: std::time::Duration,
) -> Result<Output> {
    use std::io::Read;
    let mut child = child.context("running ssh")?;
    fn keep(r: Option<impl Read + Send + 'static>) -> std::thread::JoinHandle<Vec<u8>> {
        std::thread::spawn(move || {
            let mut out = Vec::new();
            if let Some(mut r) = r {
                let _ = r.by_ref().take(OUTPUT_MAX).read_to_end(&mut out);
                let _ = std::io::copy(&mut r, &mut std::io::sink());
            }
            out
        })
    }
    let out = keep(child.stdout.take());
    let err = keep(child.stderr.take());
    let fed = input.map(|text| {
        let stdin = child.stdin.take();
        let text = text.to_string();
        std::thread::spawn(move || {
            if let Some(mut s) = stdin {
                let _ = s.write_all(text.as_bytes());
            }
        })
    });
    let start = std::time::Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if start.elapsed() >= limit {
            let _ = child.kill();
            let _ = child.wait();
            bail!(
                "the machine did not finish within {}s; cut off",
                limit.as_secs()
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    if let Some(f) = fed {
        let _ = f.join();
    }
    Ok(Output {
        status,
        stdout: out.join().unwrap_or_default(),
        stderr: err.join().unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn sh(script: &str) -> std::io::Result<std::process::Child> {
        Command::new("sh")
            .args(["-c", script])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
    }

    #[test]
    fn a_machine_that_never_finishes_is_cut_off() {
        let t = Instant::now();
        let r = finish_within(sh("sleep 30"), None, Duration::from_millis(500));
        assert!(r.is_err());
        assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
    }

    #[test]
    fn what_a_machine_writes_is_kept_up_to_a_limit() {
        let r = finish_within(
            sh("cat >/dev/null; head -c 6000000 /dev/zero; echo err >&2"),
            Some("the script\n"),
            Duration::from_secs(30),
        )
        .unwrap();
        assert!(r.status.success());
        assert_eq!(r.stdout.len() as u64, OUTPUT_MAX);
        assert_eq!(r.stderr, b"err\n");
    }
}
