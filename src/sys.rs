//! Thin wrappers around the system: commands, users, files.

use anyhow::{bail, Context, Result};
use std::ffi::CString;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub fn require_root() -> Result<()> {
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } != 0 {
        bail!("this command changes system state; run it as root (sudo thorn ...)");
    }
    Ok(())
}

/// Runs a command, failing with its stderr if it exits non-zero.
pub fn run(prog: &str, args: &[&str]) -> Result<()> {
    let out = Command::new(prog)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("running {prog}"))?;
    if !out.status.success() {
        bail!(
            "{prog} {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// Runs a command and returns its stdout.
pub fn output(prog: &str, args: &[&str]) -> Result<String> {
    let out = Command::new(prog)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("running {prog}"))?;
    if !out.status.success() {
        bail!(
            "{prog} {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub fn systemctl(args: &[&str]) -> Result<()> {
    run("systemctl", args)
}

/// "active", "inactive", "failed", ... (never errors).
pub fn unit_state(unit: &str) -> String {
    Command::new("systemctl")
        .args(["is-active", unit])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|_| "unknown".into())
}

pub fn unit_memory(unit: &str) -> Option<u64> {
    let out = output(
        "systemctl",
        &["show", "-p", "MemoryCurrent", "--value", unit],
    )
    .ok()?;
    out.trim().parse().ok()
}

pub struct UserIds {
    pub uid: u32,
    pub gid: u32,
}

/// A user from the password database: ids and home.
pub struct Passwd {
    pub uid: u32,
    pub gid: u32,
    pub home: PathBuf,
}

/// Looks a user up with getpwnam_r, into a buffer of its own. Not
/// getpwnam: its storage is shared by the whole process (in musl, a line
/// buffer it reallocates), so two threads asking at once (the API answers
/// each request on a thread) free it twice and corrupt the heap.
pub fn passwd(name: &str) -> Option<Passwd> {
    let c = CString::new(name).ok()?;
    let mut buf: Vec<libc::c_char> = vec![0; 1024];
    loop {
        // SAFETY: getpwnam_r writes only into `pw` and `buf` (whose length
        // it is given) and sets `res` to null or to `pw`.
        let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
        let mut res: *mut libc::passwd = std::ptr::null_mut();
        let rc =
            unsafe { libc::getpwnam_r(c.as_ptr(), &mut pw, buf.as_mut_ptr(), buf.len(), &mut res) };
        if rc == libc::ERANGE && buf.len() < 1 << 20 {
            let n = buf.len() * 2;
            buf.resize(n, 0);
            continue;
        }
        if rc != 0 || res.is_null() {
            return None;
        }
        // SAFETY: pw_dir points into `buf`, alive here, NUL-terminated.
        let home = unsafe { std::ffi::CStr::from_ptr(pw.pw_dir) }
            .to_str()
            .ok()?;
        return Some(Passwd {
            uid: pw.pw_uid,
            gid: pw.pw_gid,
            home: PathBuf::from(home),
        });
    }
}

pub fn lookup_user(name: &str) -> Option<UserIds> {
    passwd(name).map(|p| UserIds {
        uid: p.uid,
        gid: p.gid,
    })
}

/// A user's home directory from the password database.
pub fn user_home(name: &str) -> Option<PathBuf> {
    passwd(name).map(|p| p.home)
}

/// A system user with its own group, no password and no login shell.
pub fn create_user(name: &str, home: &Path) -> Result<UserIds> {
    if lookup_user(name).is_none() {
        let home = home.to_str().context("home path is not UTF-8")?;
        run(
            "useradd",
            &[
                "--system",
                "--user-group",
                "--home-dir",
                home,
                "--no-create-home",
                "--shell",
                "/usr/sbin/nologin",
                "--comment",
                "blackthorn session",
                name,
            ],
        )?;
    }
    lookup_user(name).with_context(|| format!("user {name} was not created"))
}

pub fn delete_user(name: &str) -> Result<()> {
    if lookup_user(name).is_some() {
        run("userdel", &[name])?;
    }
    Ok(())
}

pub fn chown(path: &Path, uid: u32, gid: u32) -> Result<()> {
    std::os::unix::fs::chown(path, Some(uid), Some(gid))
        .with_context(|| format!("chown {}", path.display()))
}

pub fn mkdir(path: &Path, mode: u32) -> Result<()> {
    std::fs::create_dir_all(path).with_context(|| format!("creating {}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .with_context(|| format!("chmod {}", path.display()))
}

/// Writes a file atomically with the given mode, owned by root unless
/// `owner` says otherwise.
pub fn write_file(path: &Path, content: &str, mode: u32, owner: Option<(u32, u32)>) -> Result<()> {
    // Some of these files are written into folders a space user owns, so
    // that user may have put anything at the temporary name: a link to
    // /etc/shadow, say. The temporary file is created anew (O_EXCL, which
    // does not follow links), and its mode and owner are set on the open
    // file, never by path.
    let tmp = path.with_file_name(format!(
        ".{}.thorn-tmp",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("file")
    ));
    let _ = std::fs::remove_file(&tmp);
    {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&tmp)
            .with_context(|| format!("writing {}", tmp.display()))?;
        f.write_all(content.as_bytes())?;
        f.set_permissions(std::fs::Permissions::from_mode(mode))?;
        if let Some((uid, gid)) = owner {
            std::os::unix::fs::fchown(&f, Some(uid), Some(gid))
                .with_context(|| format!("chown {}", tmp.display()))?;
        }
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
    Ok(())
}

pub fn which(prog: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(prog).is_file()))
        .unwrap_or(false)
}

pub fn hostname() -> String {
    std::fs::read_to_string("/etc/hostname")
        .map(|s| s.trim().to_string())
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "blackthorn".into())
}

#[cfg(test)]
mod write_tests {
    use super::*;

    /// Many threads at once, as the API's requests do (getpwnam, which
    /// this replaced, corrupted musl's heap so).
    #[test]
    fn users_are_looked_up_from_many_threads_at_once() {
        let threads: Vec<_> = (0..16)
            .map(|_| {
                std::thread::spawn(|| {
                    for _ in 0..300 {
                        let p = passwd("root").expect("root is in the password database");
                        assert_eq!(p.uid, 0);
                        assert!(passwd("no-such-user-here").is_none());
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(user_home("root"), Some(PathBuf::from("/root")));
    }

    #[test]
    fn write_file_does_not_follow_a_planted_link() {
        let d = tempfile::tempdir().unwrap();
        let victim = d.path().join("victim");
        std::fs::write(&victim, "keep me").unwrap();
        let target = d.path().join("CLAUDE.md");
        std::os::unix::fs::symlink(&victim, d.path().join(".CLAUDE.md.thorn-tmp")).unwrap();
        write_file(&target, "new", 0o644, None).unwrap();
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep me");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");
        assert!(!std::fs::symlink_metadata(&target)
            .unwrap()
            .file_type()
            .is_symlink());
    }
}
