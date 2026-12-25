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
    checked(Command::new(prog), prog, args)
}

/// A command that runs as `user` (with its own group alone), not root: for
/// talking to what that user runs. A space's tmux server, say, can make its
/// client write files (save-buffer from a hook); as root, anywhere. It may
/// also never let its client finish, so the command is ended after
/// AS_USER_SECS.
pub fn command_as(user: &str, prog: &str) -> Result<Command> {
    use std::os::unix::process::CommandExt;
    let ids = lookup_user(user).with_context(|| format!("user {user} is missing"))?;
    let mut c = Command::new("timeout");
    // Running as root, std drops the supplementary groups before setuid.
    c.args(["-k", "2", AS_USER_SECS, prog])
        .uid(ids.uid)
        .gid(ids.gid)
        .current_dir("/");
    Ok(c)
}

const AS_USER_SECS: &str = "20";

/// The most kept of what a command run as a space's user prints: what it
/// talks to (its tmux server) is the space's, and could send without end
/// into root's memory.
const AS_USER_OUTPUT: u64 = 4 << 20;

/// `output`, as `user`: ended if it prints more than AS_USER_OUTPUT.
pub fn output_as(user: &str, prog: &str, args: &[&str]) -> Result<String> {
    use std::io::Read;
    let mut child = command_as(user, prog)?
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("running {prog}"))?;
    let errs = child.stderr.take().map(|e| {
        std::thread::spawn(move || {
            let mut v = Vec::new();
            let mut e = e;
            let _ = e.by_ref().take(64 * 1024).read_to_end(&mut v);
            let _ = std::io::copy(&mut e, &mut std::io::sink());
            v
        })
    });
    let mut out = Vec::new();
    if let Some(o) = child.stdout.take() {
        let _ = o.take(AS_USER_OUTPUT + 1).read_to_end(&mut out);
    }
    if out.len() as u64 > AS_USER_OUTPUT {
        let _ = child.kill();
        let _ = child.wait();
        bail!("{prog} {} printed too much; stopped", args.join(" "));
    }
    let status = child.wait().with_context(|| format!("running {prog}"))?;
    let err = errs.and_then(|t| t.join().ok()).unwrap_or_default();
    if !status.success() {
        bail!(
            "{prog} {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&err).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// `run`, as `user`.
pub fn run_as(user: &str, prog: &str, args: &[&str]) -> Result<()> {
    output_as(user, prog, args).map(|_| ())
}

fn checked(mut cmd: Command, prog: &str, args: &[&str]) -> Result<String> {
    let out = cmd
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

/// Opens a file a user owns, for root to read: a real file of that user's,
/// not a link, pipe or device it put there (O_NONBLOCK: opening a FIFO
/// does not wait for a writer). Read it with a limit: it may still grow.
pub fn open_own(path: &Path, uid: u32) -> Result<std::fs::File> {
    use std::os::unix::fs::MetadataExt;
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    let m = f.metadata()?;
    if !m.is_file() || m.uid() != uid {
        bail!("{} is not the space's own file", path.display());
    }
    Ok(f)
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

/// The states ("active", …) and memory in use of `units`, asked at once:
/// each call of systemctl takes some 50 ms.
pub fn units_now(units: &[String]) -> std::collections::HashMap<String, (String, Option<u64>)> {
    if units.is_empty() {
        return Default::default();
    }
    let mut args = vec!["show", "-p", "Id,ActiveState,MemoryCurrent"];
    args.extend(units.iter().map(String::as_str));
    parse_units(&output("systemctl", &args).unwrap_or_default())
}

fn parse_units(shown: &str) -> std::collections::HashMap<String, (String, Option<u64>)> {
    shown
        .split("\n\n")
        .filter_map(|one| {
            let of = |k: &str| {
                one.lines()
                    .find_map(|l| l.strip_prefix(k)?.strip_prefix('='))
                    .map(str::trim)
            };
            let memory = of("MemoryCurrent").and_then(|m| m.parse().ok());
            Some((
                of("Id")?.to_string(),
                (of("ActiveState")?.to_string(), memory),
            ))
        })
        .collect()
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

/// The users something of whose still runs a `thorn` that was replaced
/// since (an update): its `thorn _run` or bridge, started before it.
pub fn users_on_a_replaced_thorn() -> std::collections::HashSet<u32> {
    use std::os::unix::fs::MetadataExt;
    let mut out = std::collections::HashSet::new();
    let Ok(dir) = std::fs::read_dir("/proc") else {
        return out;
    };
    for e in dir.flatten() {
        if !e
            .file_name()
            .to_string_lossy()
            .bytes()
            .all(|b| b.is_ascii_digit())
        {
            continue;
        }
        let Ok(exe) = std::fs::read_link(e.path().join("exe")) else {
            continue;
        };
        if replaced_thorn(&exe.to_string_lossy()) {
            if let Ok(m) = e.metadata() {
                out.insert(m.uid());
            }
        }
    }
    out
}

/// Whether /proc/PID/exe names a thorn that is no longer the file there.
fn replaced_thorn(exe: &str) -> bool {
    exe.strip_suffix(" (deleted)").is_some_and(|p| {
        p.rsplit('/')
            .next()
            .is_some_and(|n| n == "thorn" || n.starts_with("thorn."))
    })
}

/// A line for the system's journal (`journalctl -t blackthorn-space`),
/// beside wherever it is printed: what a space's `thorn _run` and its
/// bridge say is otherwise in the space's terminal alone, which keeps a
/// few screens of it. Only blackthorn's own lines go here, nothing an
/// agent wrote.
pub fn journal(key: &str, msg: &str) {
    if let Ok(s) = std::os::unix::net::UnixDatagram::unbound() {
        let line = format!(
            "<30>blackthorn-space[{}]: {key}: {}",
            std::process::id(),
            msg.lines().next().unwrap_or("")
        );
        // A unit with a /dev of its own has the link too; the socket
        // itself, should it not.
        if s.send_to(line.as_bytes(), "/dev/log").is_err() {
            let _ = s.send_to(line.as_bytes(), "/run/systemd/journal/dev-log");
        }
    }
}

/// For a service of several threads that share locks: a panic in one
/// thread ends the whole process (after saying where), so that what runs
/// it starts it again. Left running, every later use of a lock the thread
/// held would panic too, and the service would answer nothing for good.
pub fn die_on_panic() {
    let usual = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        usual(info);
        eprintln!("blackthorn: ending after this, to be started again");
        std::process::exit(101);
    }));
}

pub fn delete_user(name: &str) -> Result<()> {
    if lookup_user(name).is_none() {
        return Ok(());
    }
    // userdel refuses while anything runs as the user, and a unit just
    // stopped may leave something for a moment: end it, and try again.
    for _ in 0..5 {
        let _ = Command::new("pkill")
            .args(["-KILL", "-u", name])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let gone = Command::new("userdel")
            .arg(name)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if gone || lookup_user(name).is_none() {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
    run("userdel", &[name])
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

/// Root's folder `name` (mode `mode`) in `parent`, a folder another user
/// owns, opened. That user may have put a link there (to /root/.ssh, say)
/// or swap one in at any time, so nothing goes by path below `parent`:
/// the folder is opened without following links, its owner and mode are
/// set on what was opened, and files go in with `write_file_at`.
pub fn root_dir_in(parent: &Path, name: &str, mode: u32) -> Result<std::os::fd::OwnedFd> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    let dir: OwnedFd = std::fs::File::open(parent)
        .with_context(|| format!("opening {}", parent.display()))?
        .into();
    let d = dir.as_raw_fd();
    let n = CString::new(name)?;
    let failed = |what: &str| {
        Err(std::io::Error::last_os_error())
            .with_context(|| format!("{what} {}", parent.join(name).display()))
    };
    // SAFETY (the libc calls below): d is an open folder, n a
    // NUL-terminated name, and the fd openat returns is ours to own.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    let found = unsafe { libc::fstatat(d, n.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } == 0;
    // A link or a file where the folder goes: it goes.
    if found
        && st.st_mode & libc::S_IFMT != libc::S_IFDIR
        && unsafe { libc::unlinkat(d, n.as_ptr(), 0) } != 0
    {
        return failed("removing");
    }
    if unsafe { libc::mkdirat(d, n.as_ptr(), mode as libc::mode_t) } != 0
        && std::io::Error::last_os_error().raw_os_error() != Some(libc::EEXIST)
    {
        return failed("creating");
    }
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    let fd = unsafe { libc::openat(d, n.as_ptr(), flags) };
    if fd < 0 {
        return failed("opening");
    }
    let sub = unsafe { OwnedFd::from_raw_fd(fd) };
    if unsafe { libc::fchown(sub.as_raw_fd(), 0, 0) } != 0 {
        return failed("chown");
    }
    if unsafe { libc::fchmod(sub.as_raw_fd(), mode as libc::mode_t) } != 0 {
        return failed("chmod");
    }
    Ok(sub)
}

/// The folder `name` in `parent` as it is, opened without following a
/// link; None if there is no such folder.
pub fn dir_in(parent: &Path, name: &str) -> Result<Option<std::os::fd::OwnedFd>> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    let dir: OwnedFd = std::fs::File::open(parent)
        .with_context(|| format!("opening {}", parent.display()))?
        .into();
    let n = CString::new(name)?;
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: an open folder, a NUL-terminated name; the fd is ours to own.
    let fd = unsafe { libc::openat(dir.as_raw_fd(), n.as_ptr(), flags) };
    if fd < 0 {
        return Ok(None);
    }
    Ok(Some(unsafe { OwnedFd::from_raw_fd(fd) }))
}

/// `write_file`, into a folder opened with `root_dir_in` or `dir_in`: a
/// file owned by root, and nothing followed if the folder is not root's.
pub fn write_file_at(
    dir: &std::os::fd::OwnedFd,
    name: &str,
    content: &str,
    mode: u32,
) -> Result<()> {
    use std::os::fd::{AsRawFd, FromRawFd};
    let tmp = CString::new(format!(".{name}.thorn-tmp"))?;
    let n = CString::new(name)?;
    let d = dir.as_raw_fd();
    // SAFETY: d is an open folder; NUL-terminated names; the fd returned is
    // ours to own.
    unsafe { libc::unlinkat(d, tmp.as_ptr(), 0) };
    let fd = unsafe {
        libc::openat(
            d,
            tmp.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            mode as libc::c_uint,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error()).with_context(|| format!("writing {name}"));
    }
    {
        // SAFETY: fd was just opened and nothing else owns it.
        let mut f = unsafe { std::fs::File::from_raw_fd(fd) };
        f.write_all(content.as_bytes())?;
        f.set_permissions(std::fs::Permissions::from_mode(mode))?;
        f.sync_all()?;
    }
    // SAFETY: as above.
    if unsafe { libc::renameat(d, tmp.as_ptr(), d, n.as_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error()).with_context(|| format!("replacing {name}"));
    }
    Ok(())
}

/// Who is at the other end of a Unix socket: its pid, uid and gid.
pub fn peer_cred(conn: &std::os::unix::net::UnixStream) -> Result<libc::ucred> {
    use std::os::unix::io::AsRawFd;
    let mut cred = libc::ucred {
        pid: 0,
        uid: u32::MAX,
        gid: u32::MAX,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: getsockopt fills a ucred of the size we pass.
    let rc = unsafe {
        libc::getsockopt(
            conn.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut cred as *mut _ as *mut libc::c_void,
            &mut len,
        )
    };
    if rc != 0 {
        bail!("SO_PEERCRED failed");
    }
    Ok(cred)
}

pub fn which(prog: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(prog).is_file()))
        .unwrap_or(false)
}

/// The room on the filesystem `path` is on, as an ordinary user sees it
/// (without what it keeps for root): (available, total) bytes.
pub fn disk_space(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let c = CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: statvfs fills the struct it is given; c is a valid C string.
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
        return None;
    }
    // The fields' types differ between platforms (u32 or u64).
    #[allow(clippy::unnecessary_cast, clippy::useless_conversion)]
    let (avail, blocks, unit) = (s.f_bavail as u64, s.f_blocks as u64, s.f_frsize as u64);
    Some((avail.saturating_mul(unit), blocks.saturating_mul(unit)))
}

/// Characters that hide or reorder what is shown: controls (but newlines
/// and tabs), zero-width ones and bidirectional overrides.
pub fn hides_text(c: char) -> bool {
    (c.is_control() && c != '\n' && c != '\t')
        || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
}

/// Text a space wrote (its chats, their titles, its screen), made safe to
/// print on root's terminal: what `hides_text` shows as an escape
/// (`\u{1b}`), so the text cannot move the cursor, erase lines (of the
/// record it is in), set the title or the clipboard, or look other than it
/// is.
pub fn for_terminal(s: &str) -> std::borrow::Cow<'_, str> {
    if !s.chars().any(hides_text) {
        return std::borrow::Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len() + 16);
    for c in s.chars() {
        if hides_text(c) {
            out.extend(c.escape_unicode());
        } else {
            out.push(c);
        }
    }
    std::borrow::Cow::Owned(out)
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

    #[test]
    fn units_shown_together() {
        let u = parse_units(
            "Id=a@1.service\nActiveState=active\nMemoryCurrent=1048576\n\n\
             MemoryCurrent=[not set]\nId=a@2.service\nActiveState=inactive\n",
        );
        assert_eq!(u["a@1.service"], ("active".to_string(), Some(1_048_576)));
        assert_eq!(u["a@2.service"], ("inactive".to_string(), None));
        assert_eq!(u.len(), 2);
        assert!(parse_units("").is_empty());
    }

    #[test]
    fn a_replaced_thorn_is_told() {
        assert!(replaced_thorn("/usr/local/bin/thorn (deleted)"));
        assert!(replaced_thorn("/usr/local/bin/thorn.old (deleted)"));
        assert!(!replaced_thorn("/usr/local/bin/thorn"));
        assert!(!replaced_thorn("/usr/bin/tmux (deleted)"));
        assert!(!replaced_thorn("/home/x/thornbush (deleted)"));
    }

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
    fn folders_another_user_owns_are_not_followed() {
        let d = tempfile::tempdir().unwrap();
        let victim = d.path().join("victim");
        std::fs::create_dir(&victim).unwrap();
        let home = d.path().join("home");
        std::fs::create_dir(&home).unwrap();
        std::os::unix::fs::symlink(&victim, home.join("work")).unwrap();
        assert!(dir_in(&home, "work").unwrap().is_none());
        assert!(dir_in(&home, "missing").unwrap().is_none());
        std::fs::create_dir(home.join("real")).unwrap();
        let real = dir_in(&home, "real").unwrap().unwrap();
        std::os::unix::fs::symlink(victim.join("x"), home.join("real/.CLAUDE.md.thorn-tmp"))
            .unwrap();
        write_file_at(&real, "CLAUDE.md", "hi", 0o644).unwrap();
        assert_eq!(
            std::fs::read_to_string(home.join("real/CLAUDE.md")).unwrap(),
            "hi"
        );
        assert!(!victim.join("x").exists());
        // As root: a link where root's folder goes is replaced by the folder.
        if unsafe { libc::geteuid() } == 0 {
            std::os::unix::fs::symlink(&victim, home.join(".ssh")).unwrap();
            let ssh = root_dir_in(&home, ".ssh", 0o755).unwrap();
            write_file_at(&ssh, "config", "Host x", 0o644).unwrap();
            assert!(!victim.join("config").exists());
            assert!(std::fs::symlink_metadata(home.join(".ssh"))
                .unwrap()
                .is_dir());
        }
    }

    #[test]
    fn open_own_takes_only_real_files_of_that_user() {
        use std::os::unix::fs::MetadataExt;
        let d = tempfile::tempdir().unwrap();
        let me = std::fs::metadata(d.path()).unwrap().uid();
        let f = d.path().join("f");
        std::fs::write(&f, "x").unwrap();
        assert!(open_own(&f, me).is_ok());
        assert!(open_own(&f, me + 1).is_err());
        std::os::unix::fs::symlink(&f, d.path().join("l")).unwrap();
        assert!(open_own(&d.path().join("l"), me).is_err());
        let fifo = CString::new(d.path().join("p").to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        // Not a file, and opening it did not wait for a writer.
        assert!(open_own(&d.path().join("p"), me).is_err());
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

#[cfg(test)]
mod terminal_tests {
    use super::for_terminal;

    #[test]
    fn a_space_cannot_steer_roots_terminal() {
        assert_eq!(for_terminal("ls -l\n\tdone"), "ls -l\n\tdone");
        let t = for_terminal("rm -rf /srv/x\x1b[1A\x1b[2K\rls\u{202e}cba\x1b]52;c;ZWNobw==\x07");
        assert!(!t.chars().any(super::hides_text), "{t}");
        assert_eq!(
            t,
            "rm -rf /srv/x\\u{1b}[1A\\u{1b}[2K\\u{d}ls\\u{202e}cba\\u{1b}]52;c;ZWNobw==\\u{7}"
        );
        assert_eq!(for_terminal("\u{9b}31m"), "\\u{9b}31m", "C1 controls too");
    }
}
