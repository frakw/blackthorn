//! Machines: finding, adding, moving, blocking and checking them.

use super::*;

/// "user@100.72.0.3" or "user@[fd7a::1]" or "user@fd7a::1".
pub fn parse_target(target: &str) -> Result<(String, IpAddr)> {
    let Some((user, addr)) = target.rsplit_once('@') else {
        bail!("give the host as user@address, e.g. root@100.72.0.3");
    };
    crate::state::validate_remote_user(user)?;
    let addr = addr.trim_start_matches('[').trim_end_matches(']');
    let ip: IpAddr = addr.parse().with_context(|| {
        format!(
            "{addr:?} is not an IP address. blackthorn stores addresses, not names, so a \
             changed DNS record cannot redirect a space; use the host's (tailnet) IP"
        )
    })?;
    Ok((user.to_string(), ip))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Scan {
    pub user: String,
    pub address: IpAddr,
    pub port: u16,
    pub host_keys: Vec<String>,
    pub fingerprints: Vec<String>,
    /// For a move: whether the machine at the new address shows host keys
    /// recorded for the one moved (it is the same machine).
    #[serde(default)]
    pub same: Option<bool>,
}

/// Whether two lists of host keys share one: the same machine (a key line
/// is "type base64", maybe with a comment).
pub fn same_machine(recorded: &[String], scanned: &[String]) -> bool {
    let key = |l: &String| l.split_whitespace().take(2).collect::<Vec<_>>().join(" ");
    let known: std::collections::HashSet<String> = recorded.iter().map(key).collect();
    scanned.iter().any(|l| known.contains(&key(l)))
}

/// Reads a machine's host keys, for you to confirm before `host_add`.
/// `client` is the address of whoever asks (your SSH or browser connection).
pub fn host_scan(target: &str, port: u16, client: Option<IpAddr>) -> Result<Scan> {
    scan_target(target, port, client, None)
}

/// Reads the host keys at a registered machine's new address, for you to
/// confirm before `host_move`.
pub fn host_move_scan(name: &str, target: &str, port: u16, client: Option<IpAddr>) -> Result<Scan> {
    let mut scan = scan_target(target, port, client, Some(name))?;
    let (_, state) = ctx::read_only()?;
    scan.same = Some(same_machine(&state.host(name)?.host_keys, &scan.host_keys));
    Ok(scan)
}

/// `moving`: the registered machine that will get this address, if any.
pub(super) fn scan_target(
    target: &str,
    port: u16,
    client: Option<IpAddr>,
    moving: Option<&str>,
) -> Result<Scan> {
    sys::require_root()?;
    let (cfg, state) = ctx::read_only()?;
    if let Some(n) = moving {
        state.host(n)?;
    }
    let (user, address) = parse_target(target)?;
    refuse_address(&cfg, address, client)?;
    check_address_free(&state, address, port, moving)?;
    let host_keys = keys::scan(address, port)?;
    let fingerprints = keys::fingerprints(&host_keys)?;
    Ok(Scan {
        user,
        address,
        port,
        host_keys,
        fingerprints,
        same: None,
    })
}

pub(super) fn check_address_free(
    state: &State,
    address: IpAddr,
    port: u16,
    except: Option<&str>,
) -> Result<()> {
    if let Some((n, _)) = state
        .hosts
        .iter()
        .find(|(n, h)| Some(n.as_str()) != except && h.address == address && h.port == port)
    {
        bail!("{address} port {port} is already registered as {n}");
    }
    Ok(())
}

/// Whether an address is the hub's own (it can be bound here).
pub(super) fn hub_itself(address: IpAddr) -> bool {
    address.is_loopback()
        || address.is_unspecified()
        || std::net::UdpSocket::bind(std::net::SocketAddr::new(address, 0)).is_ok()
}

/// Machines blackthorn will not manage: they would have a path back.
pub(super) fn refuse_address(cfg: &Config, address: IpAddr, client: Option<IpAddr>) -> Result<()> {
    if hub_itself(address) {
        bail!(
            "{address} is this hub itself: a managed machine is another machine, which the spaces \
             reach and which never reaches the hub"
        );
    }
    if cfg.never_manage.contains(&address) {
        bail!(
            "{address} is listed in never_manage in {}: blackthorn must have nothing to do with it",
            paths::CONFIG_FILE
        );
    }
    if cfg.inbound.admin_from.contains(&address) || client == Some(address) {
        bail!(
            "{address} is a device you administer the hub from. A managed machine must never \
             be able to reach the hub, so it cannot be both; manage it from a space only if you \
             stop using it for administration"
        );
    }
    Ok(())
}

/// Registers a machine whose host keys you confirmed (from `host_scan`).
/// The keys are read again and must not have changed. Returns the line to
/// put in its authorized_keys.
pub fn host_add(
    name: &str,
    target: &str,
    port: u16,
    confirmed_keys: &[String],
    client: Option<IpAddr>,
) -> Result<String> {
    let mut ctx = Ctx::open()?;
    validate_name("host", name)?;
    if ctx.state.hosts.contains_key(name) {
        bail!("there is already a host named {name:?}");
    }
    let (user, address) = parse_target(target)?;
    refuse_address(&ctx.cfg, address, client)?;
    let host_keys = keys::scan(address, port)?;
    if host_keys != confirmed_keys {
        bail!("{address}'s host keys changed since you confirmed them; scan again");
    }
    keys::generate(name)?;
    ctx.state.hosts.insert(
        name.to_string(),
        Host {
            address,
            port,
            user,
            host_keys,
            os: Os::Linux,
            block: None,
            readonly: None,
            setup: None,
            setup_version: 0,
            rootless_docker: false,
            accounts: Default::default(),
            pending: Vec::new(),
            problem: None,
            ca: false,
            ca_problem: None,
            key_dropped: false,
            open_from: behind_nat(&ctx.cfg, address),
        },
    );
    ctx.commit()?;
    authorized_keys_line(&ctx.cfg, &ctx.state, name)
}

/// Gives a registered machine a new address, login or port (for example its
/// tailnet address instead of its LAN one), with host keys you confirmed
/// (from `host_move_scan`). Its spaces stay; their files and firewall rules
/// follow. Returns the new authorized_keys line, which replaces the old one
/// on the machine.
/// The machine at the new address must show a host key recorded for
/// `name` (it is the same machine), unless `new_keys`: you say it was
/// reinstalled, and compared the new keys on it.
pub fn host_move(
    name: &str,
    target: &str,
    port: u16,
    confirmed_keys: &[String],
    new_keys: bool,
    client: Option<IpAddr>,
) -> Result<String> {
    let mut ctx = Ctx::open()?;
    let recorded = ctx.state.host(name)?.host_keys.clone();
    let (user, address) = parse_target(target)?;
    refuse_address(&ctx.cfg, address, client)?;
    check_address_free(&ctx.state, address, port, Some(name))?;
    let host_keys = keys::scan(address, port)?;
    if host_keys != confirmed_keys {
        bail!("{address}'s host keys changed since you confirmed them; scan again");
    }
    if !new_keys && !same_machine(&recorded, &host_keys) {
        bail!(
            "the machine at {address} is not {name}: its host keys are not the ones recorded for \
             {name}. Only if {name} was reinstalled (new host keys), and you compared them on it, \
             move it anyway (--new-keys; on the web, the box saying so)"
        );
    }
    let open = behind_nat(&ctx.cfg, address);
    let h = ctx.state.hosts.get_mut(name).expect("exists");
    if h.open_from != open && h.setup.is_some() {
        // Its logins there get the new lines.
        h.setup_version = 0;
    }
    h.address = address;
    h.port = port;
    h.user = user;
    h.host_keys = host_keys;
    h.open_from = open;
    ctx.commit()?;
    authorized_keys_line(&ctx.cfg, &ctx.state, name)
}

/// The authorized_keys line for a host, limited to the hub's addresses.
pub fn authorized_keys_line(cfg: &Config, state: &State, name: &str) -> Result<String> {
    let from = from_for(cfg, state.host(name)?);
    keys::authorized_keys_line(name, &from)
}

/// The addresses the key lines and certificates for a machine are limited
/// to: none for one that has the limit off (Host::open_from).
pub(crate) fn from_for(cfg: &Config, h: &Host) -> Vec<IpAddr> {
    if h.open_from {
        Vec::new()
    } else {
        hub_addresses(cfg, h.address)
    }
}

/// The hub reaches a machine on the internet through NAT: the machine is
/// at a public address, and the hub's own address on the way there is a
/// private one, which the machine never sees (it sees the router's). Unless
/// ssh_from says which addresses those are.
pub(crate) fn behind_nat(cfg: &Config, target: IpAddr) -> bool {
    cfg.ssh_from.is_empty()
        && is_public(&target)
        && hub_addresses(cfg, target).iter().all(|a| !is_public(a))
}

/// An address on the internet: not private, tailnet, loopback, link-local
/// or otherwise special.
pub(crate) fn is_public(ip: &IpAddr) -> bool {
    if crate::map::is_tailnet(ip)
        || crate::map::is_lan(ip)
        || ip.is_loopback()
        || ip.is_unspecified()
    {
        return false;
    }
    match ip {
        IpAddr::V4(v) => {
            !(v.is_link_local() || v.is_broadcast() || v.is_documentation() || v.octets()[0] == 0)
        }
        IpAddr::V6(v) => (v.segments()[0] & 0xe000) == 0x2000,
    }
}

/// Turns the from="..." limit on a machine's key lines on or off. On a
/// set-up machine its logins are set up again, with the new lines.
pub fn host_open_from(name: &str, open: bool) -> Result<String> {
    let mut ctx = Ctx::open()?;
    let h = ctx
        .state
        .hosts
        .get_mut(name)
        .with_context(|| format!("no machine named {name}"))?;
    if h.open_from == open {
        return Ok(if open {
            format!("{name}'s key lines already have no address limit")
        } else {
            format!("{name}'s key lines are already limited to the hub's addresses")
        });
    }
    h.open_from = open;
    let set_up = h.setup.is_some();
    if set_up {
        h.setup_version = 0;
    }
    ctx.commit()?;
    Ok(format!(
        "{}; replace blackthorn's key line on {name} with the one shown now{}",
        if open {
            format!("{name}'s key lines no longer have an address limit")
        } else {
            format!("{name}'s key lines are limited to the hub's addresses again")
        },
        if set_up {
            ", and its spaces' logins there are set up again within a minute"
        } else {
            ""
        }
    ))
}

/// The addresses a machine sees the hub's connections come from: ssh_from
/// if set, else the source address the kernel picks on the route to it (on
/// a LAN and on a tailnet alike), else the hub's tailnet addresses.
pub(crate) fn hub_addresses(cfg: &Config, target: IpAddr) -> Vec<IpAddr> {
    if !cfg.ssh_from.is_empty() {
        return cfg.ssh_from.clone();
    }
    let route = sys::output("ip", &["route", "get", &target.to_string()]);
    match route.ok().as_deref().and_then(route_source) {
        Some(src) => vec![src],
        None => tailscale_ips(),
    }
}

/// The `src` address in `ip route get` output.
pub(super) fn route_source(out: &str) -> Option<IpAddr> {
    let words: Vec<&str> = out.split_whitespace().collect();
    words
        .windows(2)
        .find(|w| w[0] == "src")
        .and_then(|w| w[1].parse().ok())
}

pub fn host_pubkey(name: &str) -> Result<String> {
    sys::require_root()?;
    let (cfg, state) = ctx::read_only()?;
    authorized_keys_line(&cfg, &state, name)
}

/// The hub's tailnet addresses, if tailscale is installed and up.
pub fn tailscale_ips() -> Vec<IpAddr> {
    sys::output("tailscale", &["ip"])
        .map(|o| o.lines().filter_map(|l| l.trim().parse().ok()).collect())
        .unwrap_or_default()
}

/// Forgets a machine and deletes its key. Refused while spaces work on it.
pub fn host_rm(name: &str) -> Result<()> {
    let mut ctx = Ctx::open()?;
    ctx.state.host(name)?;
    let users: Vec<String> = ctx
        .state
        .spaces_on(name)
        .into_iter()
        .map(String::from)
        .collect();
    if !users.is_empty() {
        bail!(
            "spaces work on {name}: {}; take it from them first (thorn disconnect SPACE {name}), \
             or remove them (thorn rm SPACE)",
            users.join(", ")
        );
    }
    ctx.state.hosts.remove(name);
    ctx.commit()?;
    keys::remove(name)
}

/// Renames a machine. Its spaces keep working on it; what they call it in
/// SSH (`ssh <name>`) and in their instructions changes with it.
pub fn host_rename(old: &str, new: &str) -> Result<()> {
    let mut ctx = Ctx::open()?;
    validate_name("host", new)?;
    if ctx.state.hosts.contains_key(new) {
        bail!("there is already a machine named {new:?}");
    }
    let h = ctx.state.host(old)?.clone();
    let moves = [
        (paths::key_file(old), paths::key_file(new)),
        (paths::pubkey_file(old), paths::pubkey_file(new)),
        (paths::ro_key_file(old), paths::ro_key_file(new)),
        (paths::ro_pubkey_file(old), paths::ro_pubkey_file(new)),
    ];
    for (_, to) in &moves {
        if to.exists() {
            bail!("{} is in the way; move it aside first", to.display());
        }
    }
    let move_keys = |back: bool| -> Result<()> {
        for (a, b) in &moves {
            let (from, to) = if back { (b, a) } else { (a, b) };
            if from.exists() {
                std::fs::rename(from, to)
                    .with_context(|| format!("moving {} to {}", from.display(), to.display()))?;
            }
        }
        Ok(())
    };
    move_keys(false)?;
    ctx.state.hosts.remove(old);
    ctx.state.hosts.insert(new.to_string(), h);
    for s in ctx.state.spaces.values_mut() {
        for m in s.machines.iter_mut().filter(|m| m.host == old) {
            m.host = new.to_string();
        }
    }
    if let Err(e) = ctx.commit() {
        let _ = move_keys(true);
        return Err(e);
    }
    Ok(())
}

/// Cuts every space off from a machine, now. Returns when the block ends.
pub fn host_block(name: &str, secs: Option<u64>, reason: Option<String>) -> Result<Option<u64>> {
    let mut ctx = Ctx::open()?;
    ctx.state.host(name)?;
    let now = ctx.now;
    let until = secs.map(|s| now + s);
    ctx.state.hosts.get_mut(name).expect("checked").block = Some(Block {
        since: now,
        until,
        reason: reason.filter(|r| !r.trim().is_empty()),
    });
    ctx.commit()?;
    Ok(until)
}

pub fn host_unblock(name: &str) -> Result<()> {
    let mut ctx = Ctx::open()?;
    ctx.state.host(name)?;
    ctx.state.hosts.get_mut(name).expect("checked").block = None;
    ctx.commit()
}

/// Logs in with the host's key as root (not subject to the space firewall)
/// and runs `uname -s`. Records the machine's OS. Returns it.
pub fn host_check(name: &str) -> Result<Os> {
    sys::require_root()?;
    let (_, state) = ctx::read_only()?;
    let h = state.host(name)?.clone();
    let run = |cmd: &str| crate::remote::ssh(name, &h, &paths::key_file(name), &h.user, cmd, None);
    let out = run("uname -s")?;
    // 255: ssh itself failed (not let in, not reached).
    if out.status.code() == Some(255) {
        bail!(
            "could not log in to {name}: {}\nis the line from `thorn host pubkey {name}` in its authorized_keys?",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let uname = String::from_utf8_lossy(&out.stdout).to_string();
    let os = match Os::from_uname(&uname) {
        Some(os) if out.status.success() => os,
        _ => {
            // No uname: Windows, in cmd.exe or PowerShell?
            let cmd = run("echo %OS%")?;
            let ps = run("echo $env:OS")?;
            Os::from_windows(
                &String::from_utf8_lossy(&cmd.stdout),
                &String::from_utf8_lossy(&ps.stdout),
            )
            .with_context(|| {
                format!(
                    "logged in, but {name} runs {:?}; blackthorn supports Linux, macOS and Windows machines",
                    uname.trim()
                )
            })?
        }
    };
    if os != h.os {
        let mut ctx = Ctx::open()?;
        if let Some(host) = ctx.state.hosts.get_mut(name) {
            host.os = os;
        }
        ctx.commit()?;
    }
    // And how far its clock is off: certificates depend on it.
    if matches!(os, Os::Linux | Os::Macos) {
        let h = Host { os, ..h };
        match crate::clock::measure(name, &h) {
            Ok(o) => crate::clock::record(name, o),
            Err(e) => eprintln!("{e:#}"),
        }
    }
    Ok(os)
}

/// Reads a machine's host keys again. Returns the scan and whether they
/// differ from the recorded ones.
pub fn host_rescan(name: &str) -> Result<(Scan, bool)> {
    sys::require_root()?;
    let (_, state) = ctx::read_only()?;
    let h = state.host(name)?;
    let host_keys = keys::scan(h.address, h.port)?;
    let changed = host_keys != h.host_keys;
    Ok((
        Scan {
            user: h.user.clone(),
            address: h.address,
            port: h.port,
            fingerprints: keys::fingerprints(&host_keys)?,
            host_keys,
            same: None,
        },
        changed,
    ))
}

/// Saves new host keys you confirmed (from `host_rescan`).
pub fn host_rescan_confirm(name: &str, confirmed_keys: &[String]) -> Result<()> {
    let mut ctx = Ctx::open()?;
    let h = ctx.state.host(name)?.clone();
    let fresh = keys::scan(h.address, h.port)?;
    if fresh != confirmed_keys {
        bail!("{name}'s host keys changed again since you confirmed them; scan again");
    }
    ctx.state.hosts.get_mut(name).expect("exists").host_keys = fresh;
    ctx.commit()
}

/// The address of the SSH client this command runs under, if any.
pub fn ssh_client() -> Option<IpAddr> {
    std::env::var("SSH_CONNECTION")
        .ok()?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}
