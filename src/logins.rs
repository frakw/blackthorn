//! Logins of each space's own on a machine (v0.12): `bt-<key>`, an ordinary
//! user that owns /srv/<space> and runs its own containers (and, given root
//! for a time, may use sudo), and `bt-<key>-ro`, which only looks.
//!
//! Blackthorn makes them through the machine's management login: root, or
//! a user with sudo without a password. The spaces never get that login.
//! Their keys live where they cannot change them, in /etc/ssh/blackthorn
//! (sshd's AuthorizedKeysFile), each with blackthorn's logger as forced
//! command, so the machine records every command with its space, where
//! only root reads (`remote::RECORD`).
//!
//! Work that fails because the machine cannot be reached is kept in the
//! machine's `pending` list and retried every minute by the tick.

use crate::ctx::{self, Ctx};
use crate::state::{Account, Host, Pending, Problem, State};
use crate::{keys, paths, remote, sys};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

/// The helper a read-only login runs (as the space's user login, through
/// sudo) to look at that login's own rootless containers.
pub const RDOCKER: &str = "/usr/local/libexec/blackthorn-rdocker";

const RDOCKER_TEXT: &str = r#"#!/bin/sh
# Installed by blackthorn (thorn host setup). A space's read-only login runs
# this through sudo, as the space's user login, to look at its containers.
u=$(id -u)
export DOCKER_HOST="unix:///run/user/$u/docker.sock" XDG_RUNTIME_DIR="/run/user/$u"
exec docker "$@"
"#;

/// What a space with root on approval runs through sudo to ask for a
/// command as root (and what the hub runs, as root, to watch for asks).
pub const ASK: &str = "/usr/local/bin/blackthorn-ask";

/// Where asks wait, root's alone.
pub const ASK_SPOOL: &str = "/var/lib/blackthorn-ask";

/// The version of the setup a machine gets; machines with an older one are
/// set up again (2: blackthorn-ask; 4: no docker top for read-only logins;
/// 5: commands recorded where only root reads them, not the system log).
pub const SETUP_VERSION: u32 = 5;

/// blackthorn-ask. Every removal names the spool's full path, so an empty
/// id cannot widen it.
const ASK_TEXT: &str = r#"#!/bin/sh
# Installed by blackthorn (thorn host setup). A space with root on approval
# runs, through sudo:   blackthorn-ask 'COMMAND'   (a script may come on
# standard input). The command waits until someone approves it on the hub,
# then runs as root, exactly as it was asked. Exit 75: still waiting (run
# blackthorn-ask --wait ID to keep waiting); 77: not approved.
# The hub (root, never a space) runs blackthorn-ask --watch to see asks.
set -eu
umask 077
b64() { base64 | tr -d '\n'; }
who=${SUDO_USER:-}
forget() { case "$1" in [0-9a-f]*) rm -f /var/lib/blackthorn-ask/"$1".* ;; esac; }

watch() {
  [ "$(id -u)" = 0 ] || exit 2
  case "$who" in bt-*) echo "blackthorn-ask: not for a space" >&2; exit 2 ;; esac
  mkdir -p /var/lib/blackthorn-ask
  chmod 700 /var/lib/blackthorn-ask
  cd /var/lib/blackthorn-ask
  seen=" "
  n=0
  while :; do
    now=$(date +%s)
    for r in *.req; do
      [ -e "$r" ] || continue
      id=${r%.req}
      t=$(cat "$id.time" 2>/dev/null || echo 0)
      case "$seen" in
        *" $id "*) ;;
        *)
          printf 'REQ %s %s %s %s %s %s ' "$id" "$(cat "$id.user")" "$t" \
            "$(b64 <"$id.cwd")" "$(b64 <"$id.cmd")" "$(wc -c <"$id.in" | tr -d ' ')"
          b64 <"$id.in"
          echo
          seen="$seen$id "
          ;;
      esac
      if [ ! -e "$id.ok" ] && [ ! -e "$id.no" ] && [ ! -e "$id.run" ] && [ $((now - t)) -gt 600 ]; then
        echo "nobody approved it within 10 minutes" >"$id.no"
        printf 'EXPIRED %s\n' "$id"
      fi
      if [ ! -e "$id.run" ] && [ $((now - t)) -gt 3600 ]; then forget "$id"; fi
    done
    for d in *.done; do
      [ -e "$d" ] || continue
      id=${d%.done}
      printf 'DONE %s %s\n' "$id" "$(cat "$d")"
      forget "$id"
    done
    n=$((n + 1))
    [ $((n % 30)) != 0 ] || echo TICK
    sleep 1
  done
}

wait_for() {
  id=$1
  case "$id" in *[!0-9a-f]* | '') echo "blackthorn-ask: no such ask" >&2; exit 2 ;; esac
  cd /var/lib/blackthorn-ask
  [ -e "$id.req" ] && [ "$(cat "$id.user")" = "$who" ] || {
    echo "blackthorn-ask: no such ask (or it is over)" >&2; exit 2; }
  i=0
  while [ $i -lt 110 ]; do
    if mv "$id.ok" "$id.run" 2>/dev/null; then
      cmd=$(cat "$id.cmd")
      dir=$(cat "$id.cwd")
      cd "$dir" 2>/dev/null || cd /
      set +e
      sh -c "$cmd" </var/lib/blackthorn-ask/"$id".in
      rc=$?
      set -e
      echo "$rc" >/var/lib/blackthorn-ask/"$id".done
      exit $rc
    fi
    if [ -e "$id.no" ]; then
      echo "blackthorn-ask: not approved: $(cat "$id.no"). Do not try another way; ask the user." >&2
      forget "$id"
      exit 77
    fi
    sleep 1
    i=$((i + 1))
  done
  echo "blackthorn-ask: still waiting for approval; to keep waiting, run: sudo -n blackthorn-ask --wait $id" >&2
  exit 75
}

case "${1:-}" in
  --watch) watch ;;
  --wait) wait_for "${2:-}" ;;
  '' | -h | --help)
    echo "usage: sudo -n blackthorn-ask 'COMMAND'  (a script may come on standard input)" >&2
    exit 2 ;;
esac
case "$who" in bt-*) ;; *) echo "blackthorn-ask: only a space's login asks" >&2; exit 2 ;; esac
mkdir -p /var/lib/blackthorn-ask
chmod 700 /var/lib/blackthorn-ask
dir=$(pwd)
cd /var/lib/blackthorn-ask
id=$(od -An -N8 -tx1 /dev/urandom | tr -d ' \n')
printf '%s' "$*" >"$id.cmd"
printf '%s' "$who" >"$id.user"
printf '%s' "$dir" >"$id.cwd"
date +%s >"$id.time"
if [ -t 0 ]; then
  : >"$id.in"
else
  head -c 1048577 >"$id.in"
  if [ "$(wc -c <"$id.in")" -gt 1048576 ]; then
    forget "$id"
    echo "blackthorn-ask: standard input is over 1 MB" >&2
    exit 2
  fi
fi
: >"$id.req"
echo "blackthorn-ask: asked ($id); waiting for approval on the hub..." >&2
wait_for "$id"
"#;

/// The shell functions every script starts with.
const PRELUDE: &str = r#"set -eu
[ "$(id -u)" = 0 ] || { echo "this needs root" >&2; exit 1; }
have() { command -v "$1" >/dev/null 2>&1; }
# systemd's tools, where systemd runs the machine (not in every container).
sd() { [ -d /run/systemd/system ] && have "$1"; }
# apt-get install, reading the package lists again first if they are too old
# (a package they name may be gone from the mirror).
apt_install() {
  DEBIAN_FRONTEND=noninteractive apt-get install -y -q "$@" >/dev/null </dev/null 2>&1 && return 0
  apt-get update -q >/dev/null </dev/null 2>&1 || true
  DEBIAN_FRONTEND=noninteractive apt-get install -y -q "$@" >/dev/null </dev/null 2>&1 && return 0
  # A mirror can list a version it no longer has: Debian 11's security
  # archive, after its end, still names sudo 1.9.5p2-3+deb11u4 but has
  # dropped the file. Try each package's other versions, newest first.
  for _pkg in "$@"; do
    dpkg-query -W -f='${Status}' "$_pkg" 2>/dev/null | grep -q 'ok installed' && continue
    _ok=
    for _ver in $(apt-cache madison "$_pkg" 2>/dev/null | awk -F'|' '{ gsub(/ /, "", $2); if (!seen[$2]++) print $2 }'); do
      DEBIAN_FRONTEND=noninteractive apt-get install -y -q "$_pkg=$_ver" >/dev/null </dev/null 2>&1 && { _ok=1; break; }
    done
    if [ -z "$_ok" ]; then
      DEBIAN_FRONTEND=noninteractive apt-get install -y -q "$_pkg" >/dev/null </dev/null
      return 1
    fi
  done
}
home_of() { awk -F: -v u="$1" '$1 == u { print $6 }' /etc/passwd; }
comment_of() { awk -F: -v u="$1" '$1 == u { print $5 }' /etc/passwd; }
sudoers() {
  # sudoers NAME: the text on standard input, checked first.
  cat >"/etc/sudoers.d/$1.tmp"
  chmod 440 "/etc/sudoers.d/$1.tmp"
  mv -f "/etc/sudoers.d/$1.tmp" "/etc/sudoers.d/$1"
  if ! visudo -c >/dev/null 2>&1; then
    rm -f "/etc/sudoers.d/$1"
    echo "sudo rules $1 rejected by visudo" >&2
    exit 1
  fi
}
end_sessions() {
  # Ends the SSH sessions of user $1, with what they run (through sudo too,
  # where logind keeps sessions).
  if sd loginctl; then
    for s in $(loginctl list-sessions --no-legend 2>/dev/null | awk -v u="$1" '$3 == u { print $1 }'); do
      loginctl terminate-session "$s" 2>/dev/null || true
    done
  fi
  pkill -KILL -u "$1" -f '^sshd:' 2>/dev/null || true
}
"#;

/// Quotes a value for the scripts: single quotes, none inside.
fn q(s: &str) -> Result<String> {
    if s.contains('\'') || s.contains('\n') {
        bail!("{s:?} cannot go into a script");
    }
    Ok(format!("'{s}'"))
}

pub struct SetupInput<'a> {
    /// The management login and its key line (with the logger), whose
    /// line on the machine gets the logger too.
    pub admin_user: &'a str,
    pub admin_key: &'a str,
    pub admin_line: &'a str,
    /// Printed for a machine blackthorn reaches as an ordinary user: also
    /// let its key log in as root (that is what makes the setup possible).
    pub add_root: bool,
    /// The shared read-only login of before, whose sudo rule stays until
    /// it goes.
    pub legacy: Option<&'a str>,
    /// The certificate authorities to trust (public keys, a line each),
    /// and the management login's principals line (see ca.rs).
    pub ca_list: &'a str,
    pub manage_line: &'a str,
}

/// Sets a machine up for logins of each space's own. Run as root there.
/// Safe to run again.
pub fn setup_script(s: &SetupInput) -> Result<String> {
    let docker: Vec<String> = remote::DOCKER_READ
        .iter()
        .map(|a| format!("$d {a}"))
        .collect();
    let rdocker: Vec<String> = remote::DOCKER_READ
        .iter()
        .map(|a| format!("{RDOCKER} {a}"))
        .collect();
    let legacy_rule = match s.legacy {
        Some(u) => format!("{u} ALL=(root) NOPASSWD: BLACKTHORN_READ\n"),
        None => String::new(),
    };
    Ok(format!(
        r#"#!/bin/sh
# blackthorn: logins of each space's own on this machine (thorn host setup).
# Run as root. Safe to run again.
{PRELUDE}
admin_user={admin_user}
admin_key={admin_key}
admin_line={admin_line}
manage_line={manage_line}
add_root={add_root}
[ "$(uname -s)" = Linux ] || {{ echo "only Linux machines get logins of each space's own for now" >&2; exit 1; }}

# 1. The logger every blackthorn key runs first, and where it records:
# root's alone (every space's login reads the system log).
mkdir -p /usr/local/libexec {log_dir}
chown root:root {log_dir}
chmod 700 {log_dir}
cat >{record}.tmp <<'BLACKTHORN_RECORD'
{record_text}BLACKTHORN_RECORD
chmod 755 {record}.tmp
mv -f {record}.tmp {record}
cat >{logger}.tmp <<'BLACKTHORN_LOGGER'
{logger_text}BLACKTHORN_LOGGER
chmod 755 {logger}.tmp
mv -f {logger}.tmp {logger}
SSH_ORIGINAL_COMMAND=true SSH_CLIENT='0 0 0' {logger} || {{ echo "the logger does not run" >&2; exit 1; }}
cat >{rdocker}.tmp <<'BLACKTHORN_RDOCKER'
{rdocker_text}BLACKTHORN_RDOCKER
chmod 755 {rdocker}.tmp
mv -f {rdocker}.tmp {rdocker}
cat >{ask}.tmp <<'BLACKTHORN_ASK'
{ask_text}BLACKTHORN_ASK
chmod 755 {ask}.tmp
mv -f {ask}.tmp {ask}
mkdir -p {spool}
chmod 700 {spool}

# 2. sudo: for the read-only Docker commands, and root when it is given.
if ! have sudo; then
  if have apt-get; then apt_install sudo || true
  elif have dnf; then dnf install -y -q sudo >/dev/null </dev/null || true
  elif have yum; then yum install -y -q sudo >/dev/null </dev/null || true
  elif have apk; then apk add -q sudo </dev/null || true
  elif have pacman; then pacman -S --needed --noconfirm sudo >/dev/null </dev/null || true
  elif have zypper; then zypper -q -n install sudo </dev/null || true
  fi
fi
have sudo && have visudo || {{ echo "sudo is not installed and could not be" >&2; exit 1; }}
d=$(command -v docker 2>/dev/null || echo /usr/bin/docker)
sudoers blackthorn <<EOF
# Installed by blackthorn (thorn host setup). Read-only Docker commands, for
# the spaces' read-only logins.
Cmnd_Alias BLACKTHORN_READ = {docker}
Cmnd_Alias BLACKTHORN_RREAD = {rdocker_cmds}
# Every login records its commands, where only root reads them.
Cmnd_Alias BLACKTHORN_RECORD = {record} "", {record} --mine
Defaults!BLACKTHORN_RECORD !requiretty, !syslog, !use_pty
ALL ALL=(root) NOPASSWD: BLACKTHORN_RECORD
{legacy_rule}EOF
echo "bt: sudo rules"

# 3. sshd also reads key lines from {keys}, where only root writes, and
# takes certificates of blackthorn's authorities for the names listed in
# {principals}/<login>, unless it trusts other authorities already.
mkdir -p {keys} {principals}
chown root:root {keys} {principals}
chmod 755 {keys} {principals}
cat >{ca}.tmp <<'BLACKTHORN_CA'
{ca_list}
BLACKTHORN_CA
chmod 644 {ca}.tmp
mv -f {ca}.tmp {ca}
sshd=$(command -v sshd 2>/dev/null || echo /usr/sbin/sshd)
setting() {{ "$sshd" -T 2>/dev/null | awk -v k="$1" 'tolower($1) == k {{ $1 = ""; sub(/^ /, ""); print; exit }}'; }}
ca_ok=1
ca_why=
cur=$(setting trustedusercakeys)
case "$cur" in ""|none|{ca}) ;; *) ca_ok=0; ca_why="sshd trusts other authorities ($cur)" ;; esac
cur=$(setting authorizedprincipalsfile)
case "$cur" in ""|none|"{principals}/%u") ;; *) ca_ok=0; ca_why="sshd reads principals from $cur" ;; esac
conf=/etc/ssh/sshd_config
line="AuthorizedKeysFile .ssh/authorized_keys .ssh/authorized_keys2 {keys}/%u"
ca_lines="TrustedUserCAKeys {ca}
AuthorizedPrincipalsFile {principals}/%u"
if grep -Eqs '^[[:space:]]*Include[[:space:]]+/etc/ssh/sshd_config.d/' "$conf"; then
  mkdir -p /etc/ssh/sshd_config.d
  if [ "$ca_ok" = 1 ]; then
    printf '# Installed by blackthorn (thorn host setup).\n%s\n%s\n' "$line" "$ca_lines" >/etc/ssh/sshd_config.d/10-blackthorn-keys.conf
  else
    printf '# Installed by blackthorn (thorn host setup).\n%s\n' "$line" >/etc/ssh/sshd_config.d/10-blackthorn-keys.conf
  fi
else
  if ! grep -qF "{keys}/%u" "$conf"; then
    {{ printf '# blackthorn (thorn host setup):\n%s\n' "$line"; cat "$conf"; }} >"$conf.bt"
    chmod 644 "$conf.bt"
    mv -f "$conf.bt" "$conf"
  fi
  if [ "$ca_ok" = 1 ] && ! grep -qF "{ca}" "$conf"; then
    {{ printf '# blackthorn (thorn host setup):\n%s\n' "$ca_lines"; cat "$conf"; }} >"$conf.bt"
    chmod 644 "$conf.bt"
    mv -f "$conf.bt" "$conf"
  fi
  if [ -d /etc/openmediavault ]; then
    echo "bt: OpenMediaVault writes $conf again when its SSH settings are saved, which drops the lines blackthorn put at its top: copy them into those settings' extra options too"
  fi
fi
"$sshd" -t || {{ echo "sshd does not accept its configuration" >&2; exit 1; }}
if "$sshd" -T 2>/dev/null | grep -i '^authorizedkeysfile' | grep -qF "{keys}/%u"; then :; else
  echo "sshd will not read {keys}: another AuthorizedKeysFile comes first in $conf" >&2; exit 1
fi
if [ "$ca_ok" = 1 ] && [ "$(setting trustedusercakeys)" != "{ca}" ]; then
  ca_ok=0; ca_why="another TrustedUserCAKeys comes first in $conf"
fi
if sd systemctl && systemctl is-active -q ssh 2>/dev/null; then systemctl reload ssh
elif sd systemctl && systemctl is-active -q sshd 2>/dev/null; then systemctl reload sshd
elif [ -s /run/sshd.pid ]; then kill -HUP "$(cat /run/sshd.pid)"
elif [ -s /var/run/sshd.pid ]; then kill -HUP "$(cat /var/run/sshd.pid)"
else echo "bt: reload sshd yourself"
fi
echo "bt: sshd reads the spaces' key lines"
if [ "$ca_ok" = 1 ]; then echo "bt: ca: yes"; else echo "bt: ca: no ($ca_why)"; fi

# 4. Rootless Docker, where Docker is (Debian and Ubuntu).
tool=$(command -v dockerd-rootless-setuptool.sh 2>/dev/null || true)
[ -n "$tool" ] || [ ! -x /usr/share/docker.io/contrib/dockerd-rootless-setuptool.sh ] || tool=/usr/share/docker.io/contrib/dockerd-rootless-setuptool.sh
if [ -z "$tool" ] && have docker && have apt-get; then
  if dpkg -s docker-ce >/dev/null 2>&1; then pkgs="docker-ce-rootless-extras uidmap"
  elif dpkg -s docker.io >/dev/null 2>&1; then pkgs="rootlesskit uidmap"
  else pkgs=""
  fi
  if [ -n "$pkgs" ]; then
    apt_install $pkgs 2>/dev/null || true
  fi
  tool=$(command -v dockerd-rootless-setuptool.sh 2>/dev/null || true)
  [ -n "$tool" ] || [ ! -x /usr/share/docker.io/contrib/dockerd-rootless-setuptool.sh ] || tool=/usr/share/docker.io/contrib/dockerd-rootless-setuptool.sh
fi
if [ -n "$tool" ] && sd loginctl && have newuidmap; then echo "bt: rootless docker: yes"
elif ! have docker; then echo "bt: rootless docker: no (Docker is not installed)"
else echo "bt: rootless docker: no (only Debian and Ubuntu with Docker's packages for now)"
fi

# 5. The management key gets the logger too.
logged() {{
  ah=$(home_of "$1")
  ak="$ah/.ssh/authorized_keys"
  if [ -n "$ah" ] && [ -f "$ak" ] && grep -qF "$admin_key" "$ak"; then
    awk -v k="$admin_key" -v l="$admin_line" 'index($0, k) {{ print l; next }} {{ print }}' "$ak" >"$ak.bt"
    chmod 600 "$ak.bt"
    chown "$1" "$ak.bt" 2>/dev/null || true
    mv -f "$ak.bt" "$ak"
    return 0
  fi
  return 1
}}
if [ "$add_root" = 1 ]; then
  rh=$(home_of root)
  mkdir -p "$rh/.ssh"
  chmod 700 "$rh/.ssh"
  touch "$rh/.ssh/authorized_keys"
  chmod 600 "$rh/.ssh/authorized_keys"
  logged root || printf '%s\n' "$admin_line" >>"$rh/.ssh/authorized_keys"
  echo "bt: blackthorn's key logs in as root"
fi
if logged "$admin_user"; then echo "bt: management key logged"
else echo "bt: management key not found for $admin_user; its commands are not logged here"
fi
# Its certificates, for the management login (and root, when added).
principals() {{
  printf '%s\n' "$manage_line" >"{principals}/$1.tmp"
  chmod 644 "{principals}/$1.tmp"
  mv -f "{principals}/$1.tmp" "{principals}/$1"
}}
principals "$admin_user"
[ "$add_root" = 1 ] && principals root
echo "bt: done"
"#,
        admin_user = q(s.admin_user)?,
        admin_key = q(s.admin_key)?,
        admin_line = q(s.admin_line)?,
        manage_line = q(s.manage_line)?,
        add_root = if s.add_root { 1 } else { 0 },
        logger = paths::REMOTE_LOGGER,
        logger_text = remote::LOGGER,
        record = paths::REMOTE_RECORD,
        record_text = remote::RECORD,
        log_dir = remote::LOG_DIR,
        rdocker = RDOCKER,
        rdocker_text = RDOCKER_TEXT,
        ask = ASK,
        ask_text = ASK_TEXT,
        spool = ASK_SPOOL,
        docker = docker.join(", "),
        rdocker_cmds = rdocker.join(", "),
        keys = paths::REMOTE_KEYS_DIR,
        principals = crate::ca::REMOTE_PRINCIPALS,
        ca = crate::ca::REMOTE_CA,
        ca_list = {
            if s.ca_list.contains("BLACKTHORN_CA") || s.ca_list.contains('\'') {
                bail!("an odd CA key");
            }
            s.ca_list
        },
    ))
}

pub struct AccountsInput<'a> {
    pub key: &'a str,
    /// The user login too, else only the read-only one (as for the
    /// machines bridges reached before v0.16).
    pub full: bool,
    /// Its folder: /srv/<srv>.
    pub srv: Option<&'a str>,
    pub user_line: &'a str,
    pub ro_line: &'a str,
    /// The lines are principals lines (the machine takes certificates):
    /// written to the principals folder, and the key lines go.
    pub ca: bool,
}

/// Makes (or brings up to date) a space's logins on a set-up machine.
pub fn accounts_script(a: &AccountsInput) -> Result<String> {
    Ok(format!(
        r#"#!/bin/sh
# blackthorn: the logins of space {key} on this machine.
{PRELUDE}
k={key}
u="bt-$k"
ro="bt-$k-ro"
full={full}
srv={srv}
user_line={user_line}
ro_line={ro_line}
ca={ca}
shell=/bin/sh; [ -x /bin/bash ] && shell=/bin/bash
mark="blackthorn space $k"
make_user() {{
  if id "$1" >/dev/null 2>&1; then
    [ "$(comment_of "$1")" = "$mark" ] || {{ echo "a user $1 exists already and blackthorn did not make it" >&2; exit 1; }}
  else
    if have useradd; then useradd -m -c "$mark" -s "$shell" "$1"
    else adduser -D -g "$mark" -s "$shell" "$1"
    fi
    echo "bt: made $1"
  fi
  for g in adm systemd-journal; do
    if grep -q "^$g:" /etc/group; then
      if have usermod; then usermod -a -G "$g" "$1"; else addgroup "$1" "$g" 2>/dev/null || true; fi
    fi
  done
  if id -nG "$1" | tr ' ' '\n' | grep -qx docker; then
    echo "$1 is in the docker group, which is root: remove it with: gpasswd -d $1 docker" >&2
    exit 1
  fi
  let_in "$1"
}}
# sshd may let only some users or groups in (OpenMediaVault: the group
# _ssh). A group there only for SSH logins takes the space's; anything
# else is the administrator's to decide.
let_in() {{
  sshd=$(command -v sshd 2>/dev/null || echo /usr/sbin/sshd)
  conf=$("$sshd" -T 2>/dev/null || true)
  set -f
  users=$(printf '%s\n' "$conf" | awk 'tolower($1) == "allowusers" {{ for (i = 2; i <= NF; i++) print $i }}' | tr '\n' ' ')
  groups=$(printf '%s\n' "$conf" | awk 'tolower($1) == "allowgroups" {{ for (i = 2; i <= NF; i++) print $i }}' | tr '\n' ' ')
  if [ -n "$users" ]; then
    ok=
    for p in $users; do case "$1" in ${{p%%@*}}) ok=1 ;; esac; done
    if [ -z "$ok" ]; then
      echo "sshd here lets only some users in (AllowUsers $users); add $1 to them yourself" >&2
      exit 1
    fi
  fi
  if [ -n "$groups" ]; then
    mine=$(id -nG "$1")
    for p in $groups; do
      for g in $mine; do
        case "$g" in $p) set +f; return 0 ;; esac
      done
    done
    for g in $groups; do
      case "$g" in
        _ssh|ssh|sshusers|ssh-users|ssh_users|sshlogin)
          if grep -q "^$g:" /etc/group; then
            if have usermod; then usermod -a -G "$g" "$1"; else addgroup "$1" "$g"; fi
            echo "bt: $1 put in group $g, which sshd lets in"
            set +f
            return 0
          fi
          ;;
      esac
    done
    echo "sshd here lets only the groups $groups in (AllowGroups), none of them only for SSH: put $1 in one yourself" >&2
    exit 1
  fi
  set +f
}}
key_line() {{
  if [ "$ca" = 1 ]; then
    [ -d {principals} ] || {{ echo "this machine takes no certificates yet (thorn host setup)" >&2; exit 1; }}
    printf '%s\n' "$2" >"{principals}/$1.tmp"
    chmod 644 "{principals}/$1.tmp"
    mv -f "{principals}/$1.tmp" "{principals}/$1"
    rm -f "{keys}/$1"
  else
    printf '%s\n' "$2" >"{keys}/$1.tmp"
    chmod 644 "{keys}/$1.tmp"
    mv -f "{keys}/$1.tmp" "{keys}/$1"
  fi
}}
[ -d {keys} ] || {{ echo "this machine is not set up yet (thorn host setup)" >&2; exit 1; }}

make_user "$ro"
rh=$(home_of "$ro")
chown root:"$ro" "$rh"
chmod 750 "$rh"
key_line "$ro" "$ro_line"
if [ "$full" = 1 ]; then
  make_user "$u"
  uh=$(home_of "$u")
  chown "$u:$u" "$uh"
  chmod 750 "$uh"
  if have usermod; then usermod -a -G "$u" "$ro"; else addgroup "$ro" "$u" 2>/dev/null || true; fi
  key_line "$u" "$user_line"
  if [ -n "$srv" ]; then
    d="/srv/$srv"
    if [ ! -e "$d" ]; then
      mkdir -p "$d"
      chown "$u:$u" "$d"
      chmod 2750 "$d"
      echo "bt: made $d"
    else
      owner=$(stat -c %U "$d" 2>/dev/null || echo "?")
      if [ "$owner" = "$u" ]; then :
      elif [ "$owner" = UNKNOWN ] || ! id "$owner" >/dev/null 2>&1; then
        # Not handed over by itself: a space renamed to the name of one
        # removed (by someone who may only manage it) would get its files.
        echo "bt: $d was left by a removed space; not given to $u (to give it, as root here: chown -R $u:$u $d)"
      else
        echo "bt: $d belongs to $owner; not given to $u"
      fi
    fi
  fi
  if sd loginctl; then loginctl enable-linger "$u" 2>/dev/null || true; fi
  rule="$ro ALL=($u) NOPASSWD: BLACKTHORN_RREAD"
  ulog="Defaults:$u logfile={log_dir}/sudo.log, loglinelen=0, !syslog"
else
  rule=""
  ulog=""
fi
mkdir -p {log_dir}
chmod 700 {log_dir}
sudoers "bt-$k-ro" <<EOF
# Installed by blackthorn: what the read-only login of space $k may run
# with sudo. Only reading. What the space's logins run with sudo goes to
# {log_dir}/sudo.log, not the system log other spaces read.
Defaults:$ro !requiretty, !lecture
Defaults:$ro logfile={log_dir}/sudo.log, loglinelen=0, !syslog
$ulog
$ro ALL=(root) NOPASSWD: BLACKTHORN_READ
$rule
EOF

# Rootless Docker for the user login, where the machine has it.
if [ "$full" = 1 ]; then
  tool=$(command -v dockerd-rootless-setuptool.sh 2>/dev/null || true)
  [ -n "$tool" ] || [ ! -x /usr/share/docker.io/contrib/dockerd-rootless-setuptool.sh ] || tool=/usr/share/docker.io/contrib/dockerd-rootless-setuptool.sh
  uid=$(id -u "$u")
  if [ -z "$tool" ] || ! sd loginctl; then
    echo "bt: rootless docker: not on this machine"
  elif [ -f "$(home_of "$u")/.config/systemd/user/docker.service" ]; then
    echo "bt: rootless docker: ready"
  else
    systemctl start "user@$uid.service" 2>/dev/null || true
    # A file of its own (not a name in /tmp the space's login could have
    # put a link at first).
    log=$(mktemp)
    if runuser -u "$u" -- env XDG_RUNTIME_DIR="/run/user/$uid" DBUS_SESSION_BUS_ADDRESS="unix:path=/run/user/$uid/bus" "$tool" install >"$log" 2>&1; then
      echo "bt: rootless docker: ready"
    else
      echo "bt: rootless docker: failed ($(tail -n 1 "$log"))"
    fi
    rm -f "$log"
  fi
fi
echo "bt: done"
"#,
        key = q(a.key)?,
        full = if a.full { 1 } else { 0 },
        srv = q(a.srv.unwrap_or(""))?,
        user_line = q(a.user_line)?,
        ro_line = q(a.ro_line)?,
        ca = if a.ca { 1 } else { 0 },
        keys = paths::REMOTE_KEYS_DIR,
        principals = crate::ca::REMOTE_PRINCIPALS,
        log_dir = remote::LOG_DIR,
    ))
}

/// Gives a space root (sudo for anything) on its machine; with `secs`, the
/// machine takes it back by itself then too, even if the hub cannot reach
/// it at that time.
/// With `ask`: sudo only for blackthorn-ask (root on approval).
pub fn root_script(key: &str, secs: Option<u64>, ask: bool) -> Result<String> {
    let rule = if ask {
        format!("$u ALL=(root) NOPASSWD: {ASK}")
    } else {
        "$u ALL=(ALL:ALL) NOPASSWD: ALL".to_string()
    };
    Ok(format!(
        r#"#!/bin/sh
# blackthorn: root for space {key}.
{PRELUDE}
k={key}
u="bt-$k"
id "$u" >/dev/null 2>&1 || {{ echo "space $k has no login here" >&2; exit 1; }}
sudoers "bt-$k-root" <<EOF
# Installed by blackthorn: space $k has root here, until blackthorn takes it
# back (thorn root SPACE --off).
Defaults:$u !requiretty, !lecture
{rule}
EOF
if sd systemctl; then
  systemctl stop "blackthorn-unroot-$k.timer" "blackthorn-unroot-$k.service" 2>/dev/null || true
  systemctl reset-failed "blackthorn-unroot-$k.service" 2>/dev/null || true
fi
secs={secs}
if [ -n "$secs" ]; then
  if sd systemd-run; then
    systemd-run --quiet --unit="blackthorn-unroot-$k" --on-active="${{secs}}s" \
      /bin/sh -c "rm -f /etc/sudoers.d/bt-$k-root; loginctl list-sessions --no-legend 2>/dev/null | awk -v u=$u '\$3 == u {{ print \$1 }}' | xargs -r -n1 loginctl terminate-session; pkill -KILL -u $u -f '^sshd:' || true"
    echo "bt: the machine ends it by itself too"
  else
    echo "bt: no systemd here: only blackthorn ends it"
  fi
fi
echo "bt: done"
"#,
        key = q(key)?,
        secs = secs.map(|s| s.to_string()).unwrap_or_default(),
    ))
}

/// Takes a space's root away and ends its sessions (with what they run).
pub fn revoke_script(key: &str) -> Result<String> {
    Ok(format!(
        r#"#!/bin/sh
# blackthorn: no more root for space {key}.
{PRELUDE}
k={key}
u="bt-$k"
rm -f "/etc/sudoers.d/bt-$k-root"
if sd systemctl; then
  systemctl stop "blackthorn-unroot-$k.timer" "blackthorn-unroot-$k.service" 2>/dev/null || true
  systemctl reset-failed "blackthorn-unroot-$k.service" 2>/dev/null || true
fi
if id "$u" >/dev/null 2>&1; then end_sessions "$u"; fi
echo "bt: done"
"#,
        key = q(key)?,
    ))
}

/// Removes a space's logins, what they run, and (`purge`) its folder.
pub fn remove_script(key: &str, srv: Option<&str>, purge: bool) -> Result<String> {
    Ok(format!(
        r#"#!/bin/sh
# blackthorn: space {key} is gone.
{PRELUDE}
k={key}
srv={srv}
purge={purge}
rm -f "/etc/sudoers.d/bt-$k-root" "/etc/sudoers.d/bt-$k-ro"
if sd systemctl; then
  systemctl stop "blackthorn-unroot-$k.timer" "blackthorn-unroot-$k.service" 2>/dev/null || true
fi
rm -rf "{secrets}/$k"
for u in "bt-$k" "bt-$k-ro"; do
  rm -f "{keys}/$u" "{principals}/$u"
  id "$u" >/dev/null 2>&1 || continue
  [ "$(comment_of "$u")" = "blackthorn space $k" ] || {{ echo "bt: $u is not blackthorn's; left alone"; continue; }}
  if sd loginctl; then
    loginctl disable-linger "$u" 2>/dev/null || true
    loginctl terminate-user "$u" 2>/dev/null || true
  fi
  end_sessions "$u"
  pkill -KILL -u "$u" 2>/dev/null || true
  sleep 1
  h=$(home_of "$u")
  if have userdel; then userdel "$u" 2>/dev/null || userdel -f "$u"; else deluser "$u"; fi
  case "$h" in /home/bt-*) rm -rf "$h" ;; esac
  echo "bt: removed $u"
done
if [ -n "$srv" ] && [ -d "/srv/$srv" ]; then
  if [ "$purge" = 1 ]; then rm -rf "/srv/$srv"; echo "bt: removed /srv/$srv"
  else echo "bt: kept /srv/$srv"
  fi
fi
echo "bt: done"
"#,
        key = q(key)?,
        srv = q(srv.unwrap_or(""))?,
        purge = if purge { 1 } else { 0 },
        keys = paths::REMOTE_KEYS_DIR,
        principals = crate::ca::REMOTE_PRINCIPALS,
        secrets = crate::secrets::REMOTE_DIR,
    ))
}

/// Removes the shared read-only login of before, once every space there
/// has its own.
pub fn legacy_remove_script(user: &str) -> Result<String> {
    Ok(format!(
        r#"#!/bin/sh
# blackthorn: the shared read-only login {user} is no longer used.
{PRELUDE}
u={user}
if id "$u" >/dev/null 2>&1 && grep -qs blackthorn-ssh "$(home_of "$u")/.ssh/authorized_keys"; then
  end_sessions "$u"
  pkill -KILL -u "$u" 2>/dev/null || true
  sleep 1
  h=$(home_of "$u")
  if have userdel; then userdel "$u" 2>/dev/null || userdel -f "$u"; else deluser "$u"; fi
  case "$h" in /home/*) rm -rf "$h" ;; esac
  echo "bt: removed $u"
fi
if [ -f /etc/sudoers.d/blackthorn ] && grep -q "^$u ALL=" /etc/sudoers.d/blackthorn; then
  grep -v "^$u ALL=" /etc/sudoers.d/blackthorn | sudoers blackthorn
fi
echo "bt: done"
"#,
        user = q(user)?,
    ))
}

// ------------------------------------------------------------ running them

/// Runs a script as root on a machine, through its management login.
/// Returns the script's own report (its "bt: " lines, without "done").
pub fn run(name: &str, h: &Host, script: &str) -> Result<Vec<String>> {
    let cmd = if h.root_login() {
        "sh -s"
    } else {
        "sudo -n sh -s"
    };
    let out = remote::ssh(name, h, &paths::key_file(name), &h.user, cmd, Some(script))?;
    let text = String::from_utf8_lossy(&out.stdout);
    let report: Vec<String> = text
        .lines()
        .filter_map(|l| l.strip_prefix("bt: "))
        .filter(|l| *l != "done")
        .map(String::from)
        .collect();
    if !out.status.success() || !text.lines().any(|l| l == "bt: done") {
        let err = String::from_utf8_lossy(&out.stderr);
        let err = err.trim();
        if !h.root_login() && (err.contains("password is required") || err.contains("sudo:")) {
            bail!(
                "{name}: blackthorn logs in as {}, which cannot use sudo without a password; \
                 run the setup yourself as root there (thorn host setup {name} --print)",
                h.user
            );
        }
        bail!(
            "{name}: {}",
            if err.is_empty() {
                "the script did not finish"
            } else {
                err
            }
        );
    }
    Ok(report)
}

/// The key line for one of blackthorn's keys on a machine: limited to the
/// hub's addresses, restricted, with the logger.
fn logged_line(cfg: &crate::config::Config, h: &Host, public: &str) -> String {
    keys::logged_key_line(public, &crate::ops::from_for(cfg, h))
}

/// What setting a machine up did.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SetupDone {
    /// The setup script's report, then each space's.
    pub report: Vec<String>,
    /// Spaces whose logins could not be made yet (retried).
    pub waiting: Vec<String>,
}

/// The setup script for a machine, to run as root there by hand: for a
/// machine blackthorn reaches as an ordinary user (who cannot sudo), it
/// also lets blackthorn's key log in as root.
pub fn setup_print(name: &str) -> Result<String> {
    sys::require_root()?;
    let (cfg, state) = ctx::read_only()?;
    let h = state.host(name)?;
    script_for(&cfg, &state, name, !h.root_login())
}

fn script_for(
    cfg: &crate::config::Config,
    state: &State,
    name: &str,
    add_root: bool,
) -> Result<String> {
    let h = state.host(name)?;
    if h.os != crate::state::Os::Linux {
        bail!(
            "{name} runs {}; logins of each space's own are for Linux machines for now",
            h.os
        );
    }
    let admin_pub = keys::public_key(name)?;
    let admin_key = admin_pub
        .split_whitespace()
        .nth(1)
        .context("the management public key has no key part")?
        .to_string();
    let from = crate::ops::from_for(cfg, h);
    setup_script(&SetupInput {
        admin_user: &h.user,
        admin_key: &admin_key,
        admin_line: &logged_line(cfg, h, &admin_pub),
        add_root,
        legacy: h.readonly.as_deref(),
        ca_list: &crate::ca::trusted()?.join("\n"),
        manage_line: &keys::logged_key_line(crate::ca::MANAGE, &from),
    })
}

/// Sets a machine up for logins of each space's own, then makes them for
/// the spaces working on it, then removes the shared
/// read-only login of before. `run`: through the management login; else
/// you ran the printed script yourself, and blackthorn checks that its key
/// now logs in as root.
pub fn setup(name: &str, run_it: bool) -> Result<SetupDone> {
    sys::require_root()?;
    let (cfg, state) = ctx::read_only()?;
    let mut h = state.host(name)?.clone();
    let mut done = SetupDone::default();
    if run_it {
        let script = script_for(&cfg, &state, name, false)?;
        match run(name, &h, &script) {
            Ok(r) => done.report = r,
            Err(e) => {
                let mut ctx = Ctx::open()?;
                if let Some(x) = ctx.state.hosts.get_mut(name) {
                    x.problem = Some(Problem {
                        at: ctx.now,
                        text: format!("{e:#}"),
                    });
                }
                ctx.commit()?;
                return Err(e);
            }
        }
    } else {
        // The printed script let blackthorn's key in as root: use it.
        let out = remote::ssh(name, &h, &paths::key_file(name), "root", "id -u", None)?;
        let ok = out.status.success() && String::from_utf8_lossy(&out.stdout).trim() == "0";
        if !ok && !h.root_login() {
            bail!(
                "blackthorn's key does not log in to {name} as root yet: run the printed script \
                 there as root first (thorn host setup {name} --print)"
            );
        }
        if !ok {
            bail!(
                "could not log in to {name} as root: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        h.user = "root".into();
        // Ask the machine what the script found.
        let out = remote::ssh(
            name,
            &h,
            &paths::key_file(name),
            "root",
            "test -d /etc/ssh/blackthorn && echo set-up; \
             sshd=$(command -v sshd || echo /usr/sbin/sshd); \
             if \"$sshd\" -T 2>/dev/null | grep -qix 'trustedusercakeys /etc/ssh/blackthorn/ca.pub'; then \
             echo ca: yes; else echo 'ca: no (sshd does not trust the CA)'; fi; \
             if command -v dockerd-rootless-setuptool.sh >/dev/null 2>&1 || \
             [ -x /usr/share/docker.io/contrib/dockerd-rootless-setuptool.sh ]; then \
             echo rootless docker: yes; fi",
            None,
        )?;
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        if !text.lines().any(|l| l == "set-up") {
            bail!("{name} is not set up: run the printed script there as root first");
        }
        done.report = text
            .lines()
            .filter(|l| l.starts_with("rootless") || l.starts_with("ca: "))
            .map(String::from)
            .collect();
    }
    let docker = done.report.iter().any(|l| l == "rootless docker: yes");
    let ca = done.report.iter().any(|l| l == "ca: yes");
    let ca_problem = done
        .report
        .iter()
        .find_map(|l| l.strip_prefix("ca: no (").and_then(|w| w.strip_suffix(')')))
        .map(String::from);
    {
        let mut ctx = Ctx::open()?;
        // The spaces at work there now, with the machine's own login: they
        // keep it until theirs are made and let in, so the setup does not
        // take the machine away from a chat in the middle of its work.
        let now = ctx.now;
        let keep: Vec<String> = ctx
            .state
            .spaces
            .iter()
            .filter(|(n, s)| {
                !h.accounts.contains_key(&s.key)
                    && ctx.state.logins(n, now).iter().any(|l| l.host == name)
            })
            .map(|(_, s)| s.key.clone())
            .collect();
        let x = ctx
            .state
            .hosts
            .get_mut(name)
            .with_context(|| format!("{name} was removed meanwhile"))?;
        for k in keep {
            match x
                .pending
                .iter_mut()
                .find(|p| matches!(p, Pending::Accounts { key, .. } if *key == k))
            {
                Some(Pending::Accounts { keep, .. }) => *keep = true,
                _ => x.pending.push(Pending::Accounts {
                    key: k,
                    full: true,
                    keep: true,
                }),
            }
        }
        x.user = h.user.clone();
        x.setup = Some(ctx.now);
        x.setup_version = SETUP_VERSION;
        x.rootless_docker = docker;
        x.problem = None;
        x.ca = ca;
        x.ca_problem = if ca { None } else { ca_problem };
        x.pending.retain(|p| *p != Pending::Trust);
        ctx.commit()?;
    }
    let (r, waiting) = make_accounts(name)?;
    done.report.extend(r);
    done.waiting = waiting;
    if done.waiting.is_empty() {
        if let Err(e) = drop_legacy(name) {
            done.report
                .push(format!("the shared read-only login stays for now: {e:#}"));
        }
    }
    Ok(done)
}

/// The logins a machine should have: (space key, the machine's key id,
/// the space's name, for its folder).
fn wanted(state: &State, host: &str) -> Vec<(String, String, String)> {
    state
        .spaces
        .iter()
        .filter_map(|(n, s)| {
            s.machine(host)
                .map(|m| (s.key.clone(), m.key_id.clone(), n.clone()))
        })
        .collect()
}

/// Makes the logins a set-up machine is missing. Returns the report and
/// the spaces still waiting for theirs.
pub fn make_accounts(name: &str) -> Result<(Vec<String>, Vec<String>)> {
    let (cfg, state) = ctx::read_only()?;
    let h = state.host(name)?.clone();
    if h.setup.is_none() {
        return Ok((Vec::new(), Vec::new()));
    }
    let mut report = Vec::new();
    let mut waiting = Vec::new();
    for (key, key_id, space) in wanted(&state, name) {
        let full = true;
        // Made already (and, where the machine takes certificates, with
        // their names).
        if h.accounts
            .get(&key)
            .is_some_and(|a| a.full && (a.ca || !h.ca))
        {
            continue;
        }
        let made = make_one(&cfg, name, &h, &key, &key_id, &space).and_then(|r| {
            try_login(name, &h, &key, &key_id, &space)?;
            Ok(r)
        });
        match made {
            Ok(r) => {
                report.extend(r.into_iter().map(|l| format!("{space}: {l}")));
                // Root it already has (given before its logins were made, or
                // before v0.12): now on the machine too.
                let now = crate::state::now();
                let root = state
                    .spaces
                    .get(&space)
                    .and_then(|s| s.machine(name))
                    .and_then(|m| m.root.clone())
                    .filter(|r| r.active(now));
                if let Some(r) = root {
                    match root_script(&key, r.until.map(|u| u.saturating_sub(now)), r.ask)
                        .and_then(|sc| run(name, &h, &sc))
                    {
                        Ok(_) => report.push(format!("{space}: root, as it had")),
                        Err(e) => report.push(format!("{space}: root not given: {e:#}")),
                    }
                }
                let mut ctx = Ctx::open()?;
                if let Some(x) = ctx.state.hosts.get_mut(name) {
                    x.accounts.insert(
                        key.clone(),
                        Account {
                            full,
                            srv: full.then(|| space.clone()),
                            ca: h.ca,
                        },
                    );
                    x.pending
                        .retain(|p| !matches!(p, Pending::Accounts { key: k, .. } if *k == key));
                    let ours = format!("the logins of space {space}:");
                    if x.problem
                        .as_ref()
                        .is_some_and(|p| p.text.starts_with(&ours))
                    {
                        x.problem = None;
                    }
                }
                ctx.commit()?;
            }
            Err(e) => {
                report.push(format!("{space}: {e:#}"));
                waiting.push(space.clone());
                let mut ctx = Ctx::open()?;
                if let Some(x) = ctx.state.hosts.get_mut(name) {
                    // Tried again later; one that keeps its login of before
                    // keeps it meanwhile.
                    if !x
                        .pending
                        .iter()
                        .any(|p| matches!(p, Pending::Accounts { key: k, .. } if *k == key))
                    {
                        x.pending.push(Pending::Accounts {
                            key: key.clone(),
                            full,
                            keep: false,
                        });
                    }
                    x.problem = Some(Problem {
                        at: ctx.now,
                        text: format!("the logins of space {space}: {e:#}"),
                    });
                }
                ctx.commit()?;
            }
        }
    }
    Ok((report, waiting))
}

fn make_one(
    cfg: &crate::config::Config,
    name: &str,
    h: &Host,
    key: &str,
    key_id: &str,
    space: &str,
) -> Result<Vec<String>> {
    // With certificates the lines name the space's logins; else its keys.
    let (user_line, ro_line) = if h.ca {
        (
            logged_line(cfg, h, &crate::ca::user_principal(key, key_id)),
            logged_line(cfg, h, &crate::ca::ro_principal(key)),
        )
    } else {
        keys::generate_space(key, key_id)?;
        (
            logged_line(
                cfg,
                h,
                &keys::public_of(&paths::space_key_file(key, key_id))?,
            ),
            logged_line(cfg, h, &keys::public_of(&paths::space_ro_key_file(key))?),
        )
    };
    let script = accounts_script(&AccountsInput {
        key,
        full: true,
        srv: Some(space),
        user_line: &user_line,
        ro_line: &ro_line,
        ca: h.ca,
    })?;
    run(name, h, &script)
}

/// Logs in to a machine as a space's new user login there, the way the
/// space will: sshd may refuse it (a machine that lets only some users or
/// groups in), and the space is switched to it only once it gets in.
fn try_login(name: &str, h: &Host, key: &str, key_id: &str, space: &str) -> Result<()> {
    let user = paths::unix_user(key);
    let out = if h.ca {
        let (k, cert) =
            crate::ca::test_cert(space, key, &crate::ca::user_principal(key, key_id), name)?;
        let r = remote::ssh_with(name, h, &k, Some(cert.as_path()), &user, "true", None);
        let _ = std::fs::remove_file(&cert);
        r?
    } else {
        remote::ssh(
            name,
            h,
            &paths::space_key_file(key, key_id),
            &user,
            "true",
            None,
        )?
    };
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let err = err
            .lines()
            .map(str::trim)
            .rev()
            .find(|l| !l.is_empty())
            .unwrap_or("no reason given");
        bail!(
            "{user} was made there, but does not get in ({err}); the space keeps its login of \
             before meanwhile, if it had one. Does sshd there let only some users or groups in \
             (AllowUsers, AllowGroups, DenyUsers, DenyGroups)?"
        );
    }
    Ok(())
}

/// Removes the shared read-only login of before from a machine whose
/// spaces all have their own.
fn drop_legacy(name: &str) -> Result<()> {
    let (_, state) = ctx::read_only()?;
    let h = state.host(name)?.clone();
    let Some(user) = h.readonly.clone() else {
        return Ok(());
    };
    run(name, &h, &legacy_remove_script(&user)?)?;
    let mut ctx = Ctx::open()?;
    if let Some(x) = ctx.state.hosts.get_mut(name) {
        x.readonly = None;
    }
    ctx.commit()?;
    for p in [paths::ro_key_file(name), paths::ro_pubkey_file(name)] {
        let _ = std::fs::remove_file(p);
    }
    Ok(())
}

// ------------------------------------------------------------ root

/// Gives a space root on one of its machines (set up for it) until
/// `until`, or until taken back. Through the machine first; the state
/// after. With `ask`: root on approval, each root command waiting for
/// someone to approve it (only on a set-up machine). One space at a time
/// holds root on a machine: `take` takes it from the one that has it.
pub fn grant(space: &str, host: &str, until: Option<u64>, ask: bool, take: bool) -> Result<()> {
    let (_, state) = ctx::read_only()?;
    let s = state.space(space)?.clone();
    if !s.on(host) {
        bail!("{space} does not work on {host} (thorn connect {space} {host})");
    }
    let h = state.host(host)?.clone();
    if let Some(other) = state.root_holder(host, space, crate::state::now()) {
        if !take {
            bail!(
                "{other} has root on {host}; one space at a time may (take it over: --take, \
                 or take it back first: thorn root {other} --host {host} --off)"
            );
        }
        let other = other.to_string();
        drop(state);
        revoke(&other, host)?;
        return grant(space, host, until, ask, false);
    }
    if ask {
        if let Some(why) = h.why_not(host, crate::state::Want::Ask) {
            bail!("{why}");
        }
    }
    if h.setup.is_some() {
        if !h.accounts.get(&s.key).is_some_and(|a| a.full) {
            bail!(
                "{space} has no login of its own on {host} yet; it is made when the machine can be \
                 reached (or: thorn host setup {host})"
            );
        }
        let now = crate::state::now();
        run(
            host,
            &h,
            &root_script(&s.key, until.map(|u| u.saturating_sub(now)), ask)?,
        )?;
    } else if let Some(why) = h.why_not(host, crate::state::Want::Root) {
        bail!("{why}");
    }
    let mut ctx = Ctx::open()?;
    let now = ctx.now;
    let sp = ctx
        .state
        .spaces
        .get_mut(space)
        .with_context(|| format!("{space} was removed meanwhile"))?;
    let m = sp
        .machine_mut(host)
        .with_context(|| format!("{host} was taken from {space} meanwhile"))?;
    m.root = Some(crate::state::Root {
        since: now,
        until,
        ask,
    });
    let key = sp.key.clone();
    if let Some(x) = ctx.state.hosts.get_mut(host) {
        x.pending
            .retain(|p| !matches!(p, Pending::Revoke { key: k } if *k == key));
    }
    ctx.commit()?;
    drop(ctx);
    close_connections(&s);
    Ok(())
}

/// Takes a space's root on a machine away: at once on the hub (its agent
/// no longer holds a key that has it), then on the machine (or later, if
/// it cannot be reached: the tick retries).
pub fn revoke(space: &str, host: &str) -> Result<bool> {
    let mut ctx = Ctx::open()?;
    let s = ctx.state.space(space)?.clone();
    if s.machine(host).map_or(true, |m| m.root.is_none()) {
        return Ok(false);
    }
    if let Some(m) = ctx
        .state
        .spaces
        .get_mut(space)
        .and_then(|sp| sp.machine_mut(host))
    {
        m.root = None;
    }
    let set_up = ctx.state.hosts.get(host).is_some_and(|h| h.setup.is_some());
    if set_up {
        if let Some(x) = ctx.state.hosts.get_mut(host) {
            let p = Pending::Revoke { key: s.key.clone() };
            if !x.pending.contains(&p) {
                x.pending.push(p);
            }
        }
    }
    ctx.commit()?;
    drop(ctx);
    close_connections(&s);
    if set_up {
        let _ = do_pending(host);
    }
    Ok(true)
}

/// Ends a space's SSH connections on the hub (its open ones and the shared
/// connections kept for reuse), so a changed login applies at once. What
/// its chats run over SSH right then is cut off.
pub fn close_connections(s: &crate::state::Space) {
    for r in &s.agents {
        let _ = std::process::Command::new("pkill")
            .args(["-KILL", "-u", &r.user(), "-x", "ssh"])
            .status();
        if let Ok(dir) = std::fs::read_dir(paths::space_runtime(&r.key)) {
            for e in dir.flatten() {
                if e.file_name().to_string_lossy().starts_with("ssh-") {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
    }
}

/// Does what a machine still needs. Returns what was done; stops at the
/// first failure (the machine is probably not reachable).
pub fn do_pending(name: &str) -> Result<Vec<String>> {
    let (_, state) = ctx::read_only()?;
    let h = state.host(name)?.clone();
    let mut done = Vec::new();
    for p in h.pending.clone() {
        let script = match &p {
            Pending::Accounts { .. } => {
                // make_accounts goes through every login the machine lacks.
                let (r, waiting) = make_accounts(name)?;
                done.extend(r);
                if !waiting.is_empty() {
                    break;
                }
                continue;
            }
            Pending::Revoke { key } => revoke_script(key)?,
            Pending::Remove { key, srv, purge } => remove_script(key, srv.as_deref(), *purge)?,
            Pending::Trust => crate::ca::trust_script(&crate::ca::trusted()?)?,
            Pending::Secret { .. } | Pending::SecretRm { .. } => {
                let job = crate::secrets::pending_script(&state, name, &p)?;
                let (version, said) = match job {
                    Some((script, version)) => (version, run(name, &h, &script)?),
                    None => (0, Vec::new()),
                };
                let mut ctx = Ctx::open()?;
                if let Some(x) = ctx.state.hosts.get_mut(name) {
                    x.pending.retain(|q| *q != p);
                }
                crate::secrets::delivered(&mut ctx.state, name, &p, version);
                ctx.commit()?;
                done.push(match &p {
                    Pending::Secret { name: n, .. } => format!("secret {n} put there"),
                    _ => "secret removed".to_string(),
                });
                // Whether its unit was restarted, or why not.
                done.extend(said);
                continue;
            }
        };
        run(name, &h, &script)?;
        let mut ctx = Ctx::open()?;
        if let Some(x) = ctx.state.hosts.get_mut(name) {
            x.pending.retain(|q| *q != p);
            if let Pending::Remove { key, .. } = &p {
                x.accounts.remove(key);
            }
        }
        ctx.commit()?;
        if let Pending::Remove { key, .. } = &p {
            let (_, st) = ctx::read_only()?;
            if !st.spaces.values().any(|s| s.key == *key) {
                let _ = keys::remove_space(key, None);
            }
        }
        done.push(match &p {
            Pending::Revoke { key } => format!("root taken back from space {key}"),
            Pending::Remove { key, .. } => format!("logins of space {key} removed"),
            Pending::Trust => "certificate authorities sent".to_string(),
            Pending::Accounts { .. } | Pending::Secret { .. } | Pending::SecretRm { .. } => {
                unreachable!()
            }
        });
    }
    Ok(done)
}

/// Queues the removal of a space's logins from every machine that has
/// them (after the space is gone), or from `only`.
pub fn forget(state: &mut State, key: &str, purge: bool, only: Option<&str>) {
    for (n, h) in state.hosts.iter_mut() {
        if only.is_some_and(|o| o != n) {
            continue;
        }
        h.pending.retain(|p| p.key() != key);
        if let Some(a) = h.accounts.get(key) {
            h.pending.push(Pending::Remove {
                key: key.to_string(),
                srv: a.srv.clone(),
                purge,
            });
        }
    }
}

/// Queues the removal of logins of spaces that no longer work on a
/// machine (taken off it, or reaching it through a bridge before v0.16).
/// Returns the machines with something to do.
pub fn unused(state: &mut State) -> Vec<String> {
    let mut gone: Vec<(String, String)> = Vec::new();
    for (n, h) in &state.hosts {
        if h.setup.is_none() {
            continue;
        }
        let want = wanted(state, n);
        for key in h.accounts.keys() {
            let queued = h
                .pending
                .iter()
                .any(|p| matches!(p, Pending::Remove { key: k, .. } if k == key));
            if !queued && !want.iter().any(|(k, _, _)| k == key) {
                gone.push((n.clone(), key.clone()));
            }
        }
    }
    let mut hosts = Vec::new();
    for (n, key) in gone {
        forget(state, &key, false, Some(&n));
        if !hosts.contains(&n) {
            hosts.push(n);
        }
    }
    hosts
}

/// Every minute: take back root whose time ran out, retry what machines
/// still need, and set up (once an hour at most) the machines reached as
/// root that are not yet. Returns where root ended: (space, machine).
pub fn tick() -> Result<Vec<(String, String)>> {
    let mut ctx = Ctx::open()?;
    let now = ctx.now;
    let mut ended = Vec::new();
    let mut revoke = Vec::new();
    for (n, s) in ctx.state.spaces.iter_mut() {
        for m in s.machines.iter_mut() {
            if m.root.as_ref().is_some_and(|r| !r.active(now)) {
                m.root = None;
                ended.push((n.clone(), m.host.clone()));
                revoke.push((m.host.clone(), s.key.clone()));
            }
        }
    }
    let unused = unused(&mut ctx.state);
    for (host, key) in &revoke {
        if let Some(h) = ctx.state.hosts.get_mut(host) {
            if h.setup.is_some() {
                let p = Pending::Revoke { key: key.clone() };
                if !h.pending.contains(&p) {
                    h.pending.push(p);
                }
            }
        }
    }
    if !ended.is_empty() || !unused.is_empty() {
        ctx.commit()?;
    }
    let state = ctx.state.clone();
    drop(ctx);
    for (_, key) in &revoke {
        if let Some((_, s)) = state.space_by_key(key) {
            close_connections(s);
        }
    }
    for (name, h) in &state.hosts {
        if h.blocked(now) {
            continue;
        }
        let tried = h.problem.as_ref().map_or(0, |p| p.at);
        if h.setup.is_some() {
            if !h.pending.is_empty() {
                if let Err(e) = do_pending(name) {
                    eprintln!("{name}: {e:#}");
                }
            }
            // Set up by an older blackthorn: again, once an hour at most.
            if h.setup_version < SETUP_VERSION && now.saturating_sub(tried) >= 3600 {
                match setup(name, true) {
                    Ok(_) => println!("{name} set up again (setup version {SETUP_VERSION})"),
                    Err(e) => eprintln!("{name}: setting up again failed: {e:#}"),
                }
            }
            continue;
        }
        // Not set up: try once an hour, where blackthorn is root (a user
        // with sudo is set up when you ask, from the machine's page).
        if h.root_login() && h.os == crate::state::Os::Linux && now.saturating_sub(tried) >= 3600 {
            match setup(name, true) {
                Ok(d) => println!(
                    "{name} set up for logins of each space's own: {}",
                    d.report.join("; ")
                ),
                Err(e) => eprintln!("{name}: setting up failed: {e:#}"),
            }
        }
    }
    Ok(ended)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_script_has_everything() {
        let s = setup_script(&SetupInput {
            admin_user: "alice",
            admin_key: "AAAB",
            admin_line: "from=\"100.64.0.1\",restrict,command=\"/usr/local/libexec/blackthorn-ssh\" ssh-ed25519 AAAB admin",
            add_root: true,
            legacy: Some("blackthorn"),
            ca_list: "ssh-ed25519 AAAA hub\nssh-ed25519 BBBB rec",
            manage_line: "from=\"100.64.0.1\",restrict,command=\"/usr/local/libexec/blackthorn-ssh\" blackthorn-manage",
        })
        .unwrap();
        assert!(s.contains("ssh-ed25519 AAAA hub\nssh-ed25519 BBBB rec\nBLACKTHORN_CA\n"));
        assert!(s.contains("TrustedUserCAKeys /etc/ssh/blackthorn/ca.pub"));
        assert!(s.contains("AuthorizedPrincipalsFile /etc/ssh/blackthorn/principals/%u"));
        assert!(s.contains("[ \"$add_root\" = 1 ] && principals root"));
        assert!(s.starts_with("#!/bin/sh\n"));
        assert!(s.contains("add_root=1"));
        assert!(s.contains("exec \"${SHELL:-/bin/sh}\" -c \"$c\"\nBLACKTHORN_LOGGER\n"));
        assert!(s.contains(
            "Cmnd_Alias BLACKTHORN_READ = $d ps, $d ps *, $d logs *, $d stats --no-stream,"
        ));
        assert!(
            s.contains("Cmnd_Alias BLACKTHORN_RREAD = /usr/local/libexec/blackthorn-rdocker ps,")
        );
        assert!(s.contains("blackthorn ALL=(root) NOPASSWD: BLACKTHORN_READ"));
        assert!(s.contains(
            "Cmnd_Alias BLACKTHORN_RECORD = /usr/local/libexec/blackthorn-record \"\", \
             /usr/local/libexec/blackthorn-record --mine\n"
        ));
        assert!(s.contains("ALL ALL=(root) NOPASSWD: BLACKTHORN_RECORD\n"));
        assert!(
            s.find("BLACKTHORN_RECORD\n").unwrap() < s.find("BLACKTHORN_LOGGER\n").unwrap(),
            "the logger runs once in the setup, and needs what records"
        );
        assert!(s.contains("chmod 700 /var/log/blackthorn\n"));
        assert!(s.contains(
            "AuthorizedKeysFile .ssh/authorized_keys .ssh/authorized_keys2 /etc/ssh/blackthorn/%u"
        ));
        assert!(s.contains("echo \"bt: done\""));
        for bad in [
            "exec *",
            "run *",
            "inspect",
            "compose",
            "usermod -a -G docker",
        ] {
            assert!(!s.contains(bad), "{bad}");
        }
    }

    #[test]
    fn account_and_root_scripts() {
        let a = accounts_script(&AccountsInput {
            key: "a1b2c3d4",
            full: true,
            srv: Some("fig-claude"),
            user_line: "restrict ssh-ed25519 AAAA u",
            ro_line: "restrict ssh-ed25519 AAAB r",
            ca: false,
        })
        .unwrap();
        assert!(a.contains("ca=0"));
        assert!(a.contains("k='a1b2c3d4'"));
        assert!(a.contains("srv='fig-claude'"));
        assert!(a.contains("$ro ALL=(root) NOPASSWD: BLACKTHORN_READ"));
        assert!(a.contains(
            "Defaults:$ro logfile=/var/log/blackthorn/sudo.log, loglinelen=0, !syslog\n"
        ));
        assert!(a.contains(
            "ulog=\"Defaults:$u logfile=/var/log/blackthorn/sudo.log, loglinelen=0, !syslog\"\n"
        ));
        assert!(a.contains("chmod 2750 \"$d\""));
        assert!(!a.contains("NOPASSWD: ALL"), "no root here");
        let r = root_script("a1b2c3d4", Some(3600), false).unwrap();
        assert!(r.contains("$u ALL=(ALL:ALL) NOPASSWD: ALL"));
        assert!(r.contains("secs=3600"));
        assert!(root_script("a1b2c3d4", None, false)
            .unwrap()
            .contains("secs=\n"));
        let a = root_script("a1b2c3d4", None, true).unwrap();
        assert!(a.contains("$u ALL=(root) NOPASSWD: /usr/local/bin/blackthorn-ask\n"));
        assert!(!a.contains("NOPASSWD: ALL"));
        assert!(revoke_script("a1b2c3d4")
            .unwrap()
            .contains("rm -f \"/etc/sudoers.d/bt-$k-root\""));
        let rm = remove_script("a1b2c3d4", Some("fig-claude"), false).unwrap();
        assert!(rm.contains("purge=0"));
        assert!(q("it's").is_err(), "no quotes inside");
    }

    #[test]
    fn logins_wanted_on_a_machine() {
        let mut st = State::default();
        let mut s = crate::state::tests_space("fig");
        s.key = "aaaa".into();
        st.spaces.insert("fig-claude".into(), s);
        let mut s = crate::state::tests_space("nas");
        s.key = "bbbb".into();
        let mut m = crate::state::Machine::new("fig", crate::state::Access::Readonly);
        m.key_id = "0f0f0f0f".into();
        s.machines.push(m);
        st.spaces.insert("ops".into(), s);
        assert_eq!(
            wanted(&st, "fig"),
            vec![
                ("aaaa".to_string(), String::new(), "fig-claude".to_string()),
                (
                    "bbbb".to_string(),
                    "0f0f0f0f".to_string(),
                    "ops".to_string()
                )
            ]
        );
        assert_eq!(wanted(&st, "nas").len(), 1);

        // Logins left by a space that no longer works there go.
        let mut h: crate::state::Host =
            toml::from_str("address = \"100.80.0.3\"\nport = 22\nuser = \"root\"\nsetup = 1\n")
                .unwrap();
        for k in ["aaaa", "bbbb", "cccc"] {
            h.accounts.insert(k.into(), Default::default());
        }
        st.hosts.insert("fig".into(), h);
        assert_eq!(unused(&mut st), vec!["fig"]);
        assert_eq!(
            st.hosts["fig"].pending,
            vec![Pending::Remove {
                key: "cccc".into(),
                srv: None,
                purge: false
            }]
        );
        assert!(unused(&mut st).is_empty(), "queued once");
    }
}
