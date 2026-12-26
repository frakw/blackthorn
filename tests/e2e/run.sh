#!/bin/bash
# End-to-end test of blackthorn in throwaway Docker containers:
#   hub    Debian + systemd + sshd, runs thorn with a fake claude
#   t1,t2  sshd targets (managed machines)
#   admin  your laptop: SSH client, curl as the browser, oathtool as the phone
# Everything runs in its own Docker network and is removed afterwards.
#
#   cargo build && tests/e2e/run.sh [path/to/thorn]
#
# Needs Docker and permission to run a privileged container (for systemd and
# nftables inside the hub; they act on the container's own namespaces).
# No pipefail: checks below pipe into `grep -q`, which may stop reading early.
set -eu

HERE=$(cd "$(dirname "$0")" && pwd)
THORN=${1:-$HERE/../../target/debug/thorn}
P=bt-e2e-$$
NET=$P-net
pass=0
WEB_SECRET=JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP
SSH_SECRET=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ
PASSWORD='correct horse battery staple'

cleanup() {
  if [ -n "${KEEP:-}" ] && [ "${pass_all:-}" != 1 ]; then
    echo "KEEP set: containers $P-* left running; remove with: docker rm -f \$(docker ps -aq -f name=$P)"
    return
  fi
  docker rm -f "$P-hub" "$P-t1" "$P-t2" "$P-admin" >/dev/null 2>&1 || true
  docker network rm "$NET" >/dev/null 2>&1 || true
}
trap cleanup EXIT

section=start
say() { section=$*; printf '\n== %s\n' "$*"; }
ok() { pass=$((pass + 1)); printf '   ok: %s\n' "$*"; }
# On GitHub Actions also as an annotation, which the API shows without a
# login (job logs need one).
fail() {
  printf '   FAIL: %s\n' "$*"
  [ -z "${GITHUB_ACTIONS:-}" ] || printf '::error title=e2e::[%s] %s\n' "$section" "$(printf '%s' "$*" | tr '\n' ' ' | cut -c1-900)"
  exit 1
}
# A command that stops the script (set -e) outside a check.
trap '[ -z "${GITHUB_ACTIONS:-}" ] || printf "::error title=e2e::[%s] line %s failed: %s\n" "$section" "$LINENO" "$(printf "%s" "$BASH_COMMAND" | cut -c1-300)"' ERR
hub() { docker exec "$P-hub" "$@"; }
admin() { docker exec "$P-admin" "$@"; }
thorn() { hub /usr/local/bin/thorn "$@"; }
# The same, passing standard input through.
hubi() { docker exec -i "$P-hub" "$@"; }
thorni() { hubi /usr/local/bin/thorn "$@"; }
key_of() { hub awk -v n="[spaces.$1]" '$0==n{f=1;next} f&&/^key/{gsub(/"/,"",$3);print $3;exit}' /var/lib/blackthorn/state.toml; }
# Sleeps into a fresh 30-second TOTP window (each code is accepted once).
fresh_code() { sleep $((31 - $(date +%s) % 30)); admin oathtool --totp -b "$1"; }

# Waits up to $1 seconds for a space's latest reach.log line for host $3 to
# read $4.
expect_reach() {
  local secs=$1 space=$2 host=$3 want=$4 key got=""
  key=$(key_of "$space")
  for _ in $(seq "$secs"); do
    got=$(hub sh -c "grep ' $host ' /var/lib/blackthorn/spaces/$key/reach.log 2>/dev/null | tail -1 | cut -d' ' -f3")
    [ "$got" = "$want" ] && { ok "$space -> $host: $want"; return; }
    sleep 1
  done
  fail "$space -> $host: wanted $want, last saw '${got:-nothing}'"
}

tcp_open() { docker exec "$1" timeout 4 bash -c "exec 3<>/dev/tcp/$2/$3" 2>/dev/null; }

# Web: curl from the admin container with a cookie jar.
web_get() { admin curl -s -b /tmp/jar -c /tmp/jar "http://$HUB:7180$1"; }
web_post() { local path=$1; shift; admin curl -s -S -o /dev/null -w "%{redirect_url}" -b /tmp/jar -c /tmp/jar "$@" "http://$HUB:7180$path" || echo "curl-failed"; }
csrf() { web_get / | grep -o 'name="csrf" value="[0-9a-f]*"' | head -1 | cut -d'"' -f4; }

say "build images"
for i in hub target admin; do
  docker build -q -t "blackthorn-e2e-$i" -f "$HERE/Dockerfile.$i" "$HERE" >/dev/null
done

say "start containers"
docker network create "$NET" >/dev/null
for t in t1 t2; do
  docker run -d --name "$P-$t" --hostname "$t" --network "$NET" blackthorn-e2e-target >/dev/null
done
docker run -d --name "$P-admin" --hostname admin --network "$NET" blackthorn-e2e-admin >/dev/null
docker run -d --name "$P-hub" --hostname blackthorn --network "$NET" \
  --privileged --cgroupns=private --tmpfs /run --tmpfs /run/lock blackthorn-e2e-hub >/dev/null
for _ in $(seq 30); do
  hub systemctl is-system-running 2>/dev/null | grep -qE 'running|degraded' && break
  sleep 1
done
ip_of() { docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' "$P-$1"; }
T1=$(ip_of t1) T2=$(ip_of t2) HUB=$(ip_of hub) ADMIN=$(ip_of admin)
echo "   hub=$HUB t1=$T1 t2=$T2 admin=$ADMIN"

say "one-line install, from a release directory"
# A stand-in for a GitHub release: the binary and its SHA256SUMS.
hub mkdir -p /opt/release /opt/bad
docker cp "$THORN" "$P-hub:/opt/release/thorn-x86_64-linux"
docker cp "$HERE/../../install.sh" "$P-hub:/root/install.sh"
docker cp "$HERE/fake-claude" "$P-hub:/root/fake-claude"
hub sh -c 'cd /opt/release && sha256sum thorn-x86_64-linux > SHA256SUMS'
hub sh -c 'cp /opt/release/thorn-x86_64-linux /opt/bad/ && echo junk >> /opt/bad/thorn-x86_64-linux && cp /opt/release/SHA256SUMS /opt/bad/'
install_from() { hub env BLACKTHORN_DOWNLOAD="file://$1" sh /root/install.sh --no-claude 2>&1; }
out=$(install_from /opt/bad || true)
if echo "$out" | grep -q "checksum mismatch" && ! hub test -e /usr/local/bin/thorn; then
  ok "a binary that does not match SHA256SUMS is refused"
else
  fail "tampered binary: $out"
fi
out=$(install_from /opt/release) || fail "install: $out"
[ "$(hub systemctl is-active blackthorn-web.service)" = active ] && ok "the web UI is on right after install" || fail "web UI on after install"
hub grep -q '0.0.0.0:7180' /etc/blackthorn/config.toml && ok "without Tailscale it listens on every address" || fail "default listen address"
echo "$out" | grep -q "web UI: http://$HUB:7180/" && ok "install prints the web address" || fail "install prints the web address: $out"
echo "$out" | grep -q "sudo thorn web user add" && ok "and how to create the first login" || fail "first login hint"
thorn web disable >/dev/null
install_from /opt/release >/dev/null || fail "upgrade install"
[ "$(hub systemctl is-active blackthorn-web.service)" != active ] && ok "running it again upgrades without turning the web UI back on" || fail "upgrade kept web off"
hub test -e /usr/local/bin/claude && fail "the installer installed Claude Code unasked" || ok "Claude Code is not installed unless asked"
thorn agent status claude | grep -q "not installed (sudo thorn agent install claude)" && ok "thorn agent status says how to install it" || fail "claude status: $(thorn claude status 2>&1)"
hub /usr/local/bin/thorn init --claude-from /root/fake-claude >/dev/null
thorn claude status | grep -q "^installed: " && ok "thorn init --claude-from installs a given one" || fail "claude status after init: $(thorn claude status 2>&1)"

say "configure the web UI and inbound limits"
hubi sh -c "cat > /etc/blackthorn/config.toml" <<EOF
claude_bin = "/usr/local/bin/claude"
never_manage = ["192.0.2.99"]

[inbound]
admin_from = ["$ADMIN"]

[web]
listen = ["$HUB:7180"]
EOF
thorn apply >/dev/null
[ "$(hub systemctl is-active blackthorn-firewall.service)" = active ] && ok "firewall unit active" || fail "firewall unit active"
[ "$(hub systemctl is-active blackthorn-tick.timer)" = active ] && ok "tick timer active" || fail "tick timer active"
[ "$(hub systemctl is-active blackthorn-certs.timer)" = active ] && ok "and the certificates' timer, apart from it" || fail "certs timer active"

say "machines"
for t in t1 t2; do
  ip=$(ip_of $t)
  thorn host add "$t" "alice@$ip" --yes >/dev/null
  line=$(thorn host pubkey "$t")
  case "$line" in "from=\"$HUB\",restrict ssh-ed25519 "*) ok "$t key line is limited to the hub: from=\"$HUB\",restrict";; *) fail "key line: $line";; esac
  echo "$line" | docker exec -i "$P-$t" sh -c 'cat >> /home/alice/.ssh/authorized_keys; chown alice /home/alice/.ssh/authorized_keys; chmod 600 /home/alice/.ssh/authorized_keys'
  thorn host check "$t" | grep -q "(linux)" && ok "host check $t learns its OS" || fail "host check $t learns its OS"
done
out=$(thorn host limit t2 off)
echo "$out" | grep -q "no longer have an address limit" && echo "$out" | tail -1 | grep -q '^restrict ssh-ed25519 ' && ok "thorn host limit off drops the key line's from=" || fail "limit off: $out"
thorn host limit t2 on | tail -1 | grep -q "^from=\"$HUB\",restrict ssh-ed25519 " && ok "and on brings it back" || fail "limit on: $(thorn host pubkey t2)"
# Same machine, re-registered at its address (here unchanged): spaces stay.
thorn host set-address t2 "alice@$T2" --yes | grep -q "replace its blackthorn line" && ok "host set-address" || fail "host set-address"
thorn host check t2 | grep -q "(linux)" && ok "t2 still logs in after set-address" || fail "t2 after set-address"
thorn host set-address t2 "alice@$T1" --yes 2>&1 | grep -q "already registered as t1" && ok "set-address refuses another machine's address" || fail "set-address to t1's address"
thorn host set-address t2 "root@$HUB" --yes 2>&1 | grep -q "is this hub itself" && ok "and the hub's own" || fail "set-address to the hub: $(thorn host set-address t2 "root@$HUB" --yes 2>&1)"
thorn host set-address t2 "alice@$T2" --yes | grep -q "it is the same machine" && ok "a move to where the same machine answers says so" || fail "set-address same machine"
thorn host add laptop "me@$ADMIN" --yes 2>&1 | grep -q "device you administer" && ok "refuses to manage an admin device" || fail "refuses to manage an admin device"
thorn host add hs "me@192.0.2.99" --yes 2>&1 | grep -q "never_manage" && ok "refuses a never_manage address" || fail "refuses a never_manage address"

say "the hub refuses connections from managed machines"
tcp_open "$P-admin" "$HUB" 22 && ok "admin device reaches hub ssh" || fail "admin device reaches hub ssh"
if tcp_open "$P-t1" "$HUB" 22; then fail "t1 opened a connection to the hub"; else ok "t1 cannot connect to the hub"; fi
if tcp_open "$P-t1" "$HUB" 7180; then fail "t1 reached the web port"; else ok "t1 cannot reach the web port"; fi
hub nft list set inet blackthorn tried4 | grep -q "$T1" && ok "and the hub noted that t1 tried (for notifications)" || fail "tried4 set has t1"

say "spaces"
thorn new t1 | grep -q "created space t1-claude" && ok "thorn new t1 creates t1-claude" || fail "thorn new t1 creates t1-claude"
thorn new t2 --single --rc-name t2-hub >/dev/null
thorn ls | grep -q "needs login" && ok "new Claude spaces wait for sign-in" || fail "new Claude spaces wait for sign-in"
echo good-code | thorni login t2-claude >/dev/null && ok "t2-claude signed in from the command line" || fail "t2-claude signed in from the command line"

say "web UI"
printf '%s\n%s\n' "$PASSWORD" "$(hub /usr/local/bin/thorn _totp $WEB_SECRET)" \
  | thorni web user add frakw --totp-secret "$WEB_SECRET" | grep -q "account frakw added" && ok "web account with TOTP" || fail "web account with TOTP"
thorn web enable >/dev/null
for _ in $(seq 20); do tcp_open "$P-admin" "$HUB" 7180 && break; sleep 0.5; done
[ "$(hub systemctl show -p User --value blackthorn-web)" = blackthorn-web ] && ok "web UI runs as the unprivileged blackthorn-web user" || fail "web UI runs as the unprivileged blackthorn-web user"
[ "$(admin curl -s -o /dev/null -w '%{redirect_url}' "http://$HUB:7180/")" = "http://$HUB:7180/login" ] && ok "pages need a login" || fail "pages need a login"
admin curl -sI "http://$HUB:7180/login" | grep -qi "content-security-policy: default-src 'none'" && ok "strict CSP header" || fail "strict CSP header"
r=$(web_post /login --data-urlencode "user=frakw" --data-urlencode "password=$PASSWORD" --data-urlencode "code=000000")
case "$r" in *"/login?err="*) ok "wrong code refused";; *) fail "login with a wrong code: $r";; esac
code=$(fresh_code $WEB_SECRET)
r=$(web_post /login --data-urlencode "user=frakw" --data-urlencode "password=$PASSWORD" --data-urlencode "code=$code")
[ "$r" = "http://$HUB:7180/" ] && ok "login with password + TOTP" || fail "login with password + TOTP"
r=$(web_post /login --data-urlencode "user=frakw" --data-urlencode "password=$PASSWORD" --data-urlencode "code=$code" --data-urlencode "chat=1")
case "$r" in *"used%20already"*) ok "a code used a moment ago is said to be used, not wrong";; *) fail "reused code: $r";; esac
admin curl -s -H "Accept-Language: zh-TW" "$r" | grep -q "每個碼只能用一次" && ok "in the browser's language" || fail "reused code, translated"
r=$(admin curl -s -o /dev/null -w '%{redirect_url}' -b /tmp/jar "$r&next=/spaces")
[ "$r" = "http://$HUB:7180/spaces" ] && ok "and a browser that is logged in goes on from there" || fail "login page while logged in: $r"
r=$(admin curl -s -o /dev/null -w '%{http_code}' -b "bt_session=$(printf '0%.0s' $(seq 64))" "http://$HUB:7180/login")
[ "$r" = 200 ] && ok "one whose session is no good gets the login page" || fail "login page with an old session: $r"
code=$(fresh_code $WEB_SECRET)
h=$(admin curl -s -D - -o /dev/null -c /tmp/jar5 "http://$HUB:7180/login" --data-urlencode "user=frakw" --data-urlencode "password=$PASSWORD" --data-urlencode "code=$code" --data-urlencode "chat=1")
echo "$h" | grep -qi '^set-cookie: bt_chat=[0-9a-f]\{64\}' && ok "one code logs in and unlocks chats, when asked" || fail "login with chat: $h"
web_get / | grep -q '<svg class="map' && ok "map page draws the SVG map" || fail "map page draws the SVG map: $(web_get / | sed 's/<svg class="logo".*<\/svg>//' | head -c 1500)"
web_get /map.svg | grep -q 't1-claude' && ok "map shows t1-claude" || fail "map shows t1-claude"
web_get /map.svg | grep -q 'class="frame kind-machine"' && ok "the map frames what runs on the hub" || fail "map frame"
C=$(csrf)
[ -n "$C" ] && ok "got a CSRF value" || fail "got a CSRF value"
r=$(web_post /space/t1-claude/login --data-urlencode "csrf=wrong")
case "$r" in *"stale"*) ok "a form without the right CSRF value is refused";; *) fail "csrf: $r";; esac
page=$(admin curl -s -b /tmp/jar -c /tmp/jar --data-urlencode "csrf=$C" "http://$HUB:7180/space/t1-claude/login")
echo "$page" | grep -q 'https://claude.example/oauth/authorize' && ok "web sign-in shows Claude's sign-in link" || fail "web sign-in shows Claude's sign-in link"
r=$(web_post /space/t1-claude/login-finish --data-urlencode "csrf=$C" --data-urlencode "code=good-code")
case "$r" in *"ok=signed"*) ok "web sign-in finished with the pasted code";; *) fail "sign-in: $r";; esac

say "each space reaches only its own machine"
expect_reach 30 t1-claude t1 ok
expect_reach 10 t1-claude t2 FAIL
expect_reach 20 t2-claude t2 ok
expect_reach 10 t2-claude t1 FAIL
k1=$(key_of t1-claude)
if hub runuser -u "bt-$k1" -- timeout 5 bash -c "exec 3<>/dev/tcp/$T2/22" 2>/dev/null; then
  fail "t1-claude opened a TCP connection to t2"
else
  ok "t1-claude cannot open TCP to t2 even by IP"
fi
if hub runuser -u "bt-$k1" -- timeout 5 bash -c "exec 3<>/dev/tcp/$T1/80" 2>/dev/null; then
  fail "t1-claude reached t1 on a port other than ssh"
else
  ok "t1-claude cannot reach t1 on other ports"
fi
n=$(hub env SSH_AUTH_SOCK="/run/blackthorn-agent/$k1/agent.sock" ssh-add -L | wc -l)
[ "$n" = 1 ] && ok "t1-claude's agent holds 1 key" || fail "t1-claude's agent holds 1 key"
if hub runuser -u "bt-$k1" -- test -r /etc/blackthorn/keys/t1; then
  fail "space user can read the private key file"
else
  ok "space user cannot read private key files"
fi

say "agents were started the right way"
a1=$(hub tail -1 "/var/lib/blackthorn/spaces/$k1/fake-claude.args")
echo "$a1" | grep -q -- '^remote-control --no-create-session-in-dir --spawn same-dir --capacity 8 --remote-control-session-name-prefix t1-claude' && ok "t1-claude: server mode, no empty chat at start" || fail "t1-claude: server mode"
k2=$(key_of t2-claude)
a2=$(hub tail -1 "/var/lib/blackthorn/spaces/$k2/fake-claude.args")
echo "$a2" | grep -q -- '--session-id .* --remote-control --remote-control-session-name-prefix t2-hub' && ok "t2-claude: single mode, its chat named on its own, t2-hub only as a prefix" || fail "t2-claude: single mode: $a2"
hub test -f "/var/lib/blackthorn/spaces/$k1/t1-claude/CLAUDE.md" && ok "instructions in CLAUDE.md, in a folder named for the Claude app" || fail "instructions written to CLAUDE.md"
hub grep -q "\"/var/lib/blackthorn/spaces/$k1/t1-claude\"" "/var/lib/blackthorn/spaces/$k1/.claude.json" && ok "that folder is trusted" || fail "folder trust"
hub runuser -u "bt-$k1" -- ln -s /etc/shadow "/var/lib/blackthorn/spaces/$k1/t1-claude/.CLAUDE.md.thorn-tmp"
thorn apply >/dev/null
hub sh -c 'head -1 /etc/shadow | grep -q "^root:"' && [ "$(hub stat -c %U /etc/shadow)" = root ] && ok "a link planted where root writes CLAUDE.md is not followed" || fail "/etc/shadow was touched through a planted link"

say "a space on two machines"
out=$(thorn connect t1-claude t2 2>&1) && fail "read-only on a machine without such a login: $out" || ok "no read-only login on t2 yet: refused"
thorn connect t1-claude t2 --access user | grep -q "works on t2 too" && ok "thorn connect adds a machine" || fail "connect"
expect_reach 15 t1-claude t2 ok
expect_reach 5 t2-claude t1 FAIL
hub grep -q 'works on the machines `t1` and `t2`' "/var/lib/blackthorn/spaces/$k1/t1-claude/CLAUDE.md" && ok "CLAUDE.md lists both machines" || fail "CLAUDE.md lists both machines"
thorn ls | grep "^t1-claude " | grep -q "t1,t2" && ok "thorn ls lists both" || fail "ls machines: $(thorn ls)"
web_get /space/t1-claude | grep -q 'id="machines"' && ok "the space page has a Machines card" || fail "machines card"
out=$(thorn access t1-claude user 2>&1) && fail "access without --host on two machines: $out" || ok "access asks which machine"
echo "$out" | grep -q -- "--host" && ok "and says how" || fail "access hint: $out"
thorn disconnect t1-claude t2 | grep -q "no longer works on t2" && ok "thorn disconnect" || fail "disconnect"
expect_reach 10 t1-claude t2 FAIL
out=$(thorn disconnect t1-claude t1 2>&1) && fail "took a space's only machine: $out" || ok "a space keeps its last machine"

say "web: block and unblock a machine; harmful actions need a fresh code"
r=$(web_post /host/t2/block --data-urlencode "csrf=$C" --data-urlencode "duration=15m" --data-urlencode "reason=from the web")
case "$r" in *"ok=blocked"*) ok "blocked t2 from the web";; *) fail "web block: $r";; esac
expect_reach 10 t2-claude t2 FAIL
web_post /host/t2/unblock --data-urlencode "csrf=$C" >/dev/null
expect_reach 15 t2-claude t2 ok
r=$(web_post /host/t2/rm --data-urlencode "csrf=$C" --data-urlencode "code=123456")
case "$r" in *"fresh%20code"*) ok "removing a machine without a fresh code is refused";; *) fail "step-up: $r";; esac
thorn host ls | grep -q '^t2 ' && ok "t2 is still there" || fail "t2 is still there"

say "settings, from the web and the command line"
web_get /settings | grep -q 'name="inbound.admin_from"' && ok "the settings page lists admin_from" || fail "settings page"
web_get / | grep -q "v$(thorn --version | cut -d' ' -f2)<" && ok "the web UI shows its version" || fail "version in the web UI"
admin curl -s "http://$HUB:7180/static/logo.svg" | grep -q "<svg" && ok "the logo is served" || fail "logo"
# What a phone needs to put the hub on its home screen, reachable before a
# login (a browser fetches a manifest without the page's cookies).
m=$(admin curl -s -D - "http://$HUB:7180/static/app.webmanifest")
echo "$m" | grep -qi "^content-type: application/manifest+json" && echo "$m" | grep -q '"display": "standalone"' && ok "the web app manifest is served" || fail "manifest: $m"
[ "$(admin curl -s "http://$HUB:7180/static/icon-512.png" | head -c 4 | tail -c 3)" = PNG ] && [ "$(admin curl -s "http://$HUB:7180/static/apple-touch-icon.png" | head -c 4 | tail -c 3)" = PNG ] && ok "with its icons" || fail "icons"
admin curl -s "http://$HUB:7180/login" | grep -q '<link rel="manifest" href="/static/app.webmanifest">' && admin curl -sI "http://$HUB:7180/login" | grep -qi "content-security-policy:.*manifest-src 'self'" && ok "and pages name it, as the policy lets them" || fail "manifest link"
# The hub's own files are asked for under an address that changes with them, and kept.
src=$(web_get / | grep -o '/static/app\.js?v=[0-9a-f]*' | head -1)
[ -n "$src" ] && admin curl -s -o /dev/null -D - "http://$HUB:7180$src" | grep -qi "^cache-control: .*immutable" && ok "a browser may keep the script" || fail "script cache: $src $(admin curl -s -o /dev/null -D - "http://$HUB:7180$src" | head -12)"
admin curl -s -o /dev/null -D - "http://$HUB:7180/static/app.js" | grep -qi "^cache-control: no-store" && ok "but not under its bare address" || fail "bare script cache"
web_get / | grep -q '/static/app\.css?v=[0-9a-f]' && ok "and the style sheet" || fail "css address"
code=$(fresh_code $WEB_SECRET)
r=$(web_post /settings --data-urlencode "csrf=$C" --data-urlencode "inbound.admin_from=192.0.2.77" --data-urlencode "code=$code")
case "$r" in *"lock%20you%20out"*) ok "a setting that would lock you out is refused";; *) fail "lock-out guard: $r";; esac
code=$(fresh_code $WEB_SECRET)
r=$(web_post /settings --data-urlencode "csrf=$C" --data-urlencode "inbound.deny_from=192.0.2.50" --data-urlencode "code=$code")
case "$r" in *"ok=saved"*) ok "a setting saved from the web";; *) fail "web settings: $r";; esac
thorn firewall show | grep -q "192.0.2.50" && ok "and applied to the firewall at once" || fail "setting applied"
thorn config set inbound.deny_from "" >/dev/null && ! hub grep -q "192.0.2.50" /etc/blackthorn/config.toml && ok "thorn config set empties a list" || fail "config set"
hub env SSH_CONNECTION="192.0.2.9 50000 $HUB 22" /usr/local/bin/thorn config set inbound.admin_from 192.0.2.77 2>&1 | grep -q "lock you out" && ok "the command line refuses to lock out its SSH user too" || fail "CLI lock-out guard"

say "chats of a space: list, name, delete"
dir="/var/lib/blackthorn/spaces/$k1/.claude/projects/-var-lib-blackthorn-spaces-$k1-work"
cid=4a1f0c2e-1111-4222-8333-444455556666
hub runuser -u "bt-$k1" -- sh -c "mkdir -p '$dir' && echo '{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"check the disks\"}}' > '$dir/$cid.jsonl'"
hub runuser -u "bt-$k1" -- ln -s /etc/shadow "$dir/5b2e1d3f-1111-4222-8333-444455556666.jsonl"
thorn chat ls t1-claude | grep -q "check the disks" && ok "thorn chat ls names a chat by its first message" || fail "chat ls"
thorn chat ls t1-claude | grep -q "5b2e1d3f" && fail "chat ls followed a planted link" || ok "chat ls skips links the space user planted"
say "exporting a chat"
hub runuser -u "bt-$k1" -- sh -c "echo '{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"model\":\"claude-fable-5-2\",\"content\":[{\"type\":\"text\",\"text\":\"Disks are **fine**\"},{\"type\":\"tool_use\",\"id\":\"tu1\",\"name\":\"Bash\",\"input\":{\"command\":\"df -h\"}}]}}' >> '$dir/$cid.jsonl'"
hub runuser -u "bt-$k1" -- sh -c "echo '{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"tu1\",\"content\":\"/dev/sda1 42%\"}]}}' >> '$dir/$cid.jsonl'"
md=$(thorn chat export t1-claude 4a1f 2>&1)
echo "$md" | grep -q "^# check the disks" && echo "$md" | grep -q "^## Claude" && echo "$md" | grep -q "Disks are \*\*fine\*\*" && echo "$md" | grep -q "^/dev/sda1 42%" && ok "thorn chat export writes Markdown, with what the tools gave back" || fail "chat export md: $md"
oa=$(thorn chat export t1-claude 4a1f -f openai 2>&1)
echo "$oa" | grep -q '"content": "Disks are \*\*fine\*\*"' && echo "$oa" | grep -q '"model": "claude-fable-5-2"' && ok "and the chat messages in OpenAI's format" || fail "chat export openai: $oa"
thorn chat export t1-claude 4a1f -f json -o /tmp/chat.json | grep -q "wrote /tmp/chat.json" && hub grep -q '"format": "blackthorn.chat/1"' /tmp/chat.json && ok "and all of it as JSON, to a file" || fail "chat export json"
h=$(admin curl -s -D - -b /tmp/jar "http://$HUB:7180/space/t1-claude/claude/chat/$cid/export?format=html")
echo "$h" | grep -qi 'content-disposition: attachment; filename="t1-claude-check-the-disks-4a1f0c2e.html"' && echo "$h" | grep -q "<strong>fine</strong>" && ok "the web gives an HTML file to save" || fail "web chat export: $(echo "$h" | head -c 600)"
web_get "/space/t1-claude/claude/chat/$cid" | grep -q "Export this chat" && ok "from the chat page's Export button" || fail "export button"
thorn chat rm t1-claude 5b2e1d3f 2>&1 | grep -q "no chat" && ok "and will not delete through one" || fail "rm through a link"
thorn chat rm t1-claude 4a1f 2>&1 | grep -q "running" && ok "a chat in use is not deleted" || fail "chat rm while in use"
hub touch -h -d '2 hours ago' "$dir/$cid.jsonl"
# Claude Code's list of its live processes names the chat: running, however old.
pid=$(hub pgrep -o -u "bt-$k1")
hub runuser -u "bt-$k1" -- sh -c "mkdir -p /var/lib/blackthorn/spaces/$k1/.claude/sessions && echo '{\"pid\":$pid,\"sessionId\":\"$cid\",\"kind\":\"bg\"}' > /var/lib/blackthorn/spaces/$k1/.claude/sessions/$pid.json"
thorn chat ls t1-claude | grep -q "check the disks  (running)" && ok "a chat Claude Code lists as live is running" || fail "live chat in ls: $(thorn chat ls t1-claude)"
hub rm -f "/var/lib/blackthorn/spaces/$k1/.claude/sessions/$pid.json"
web_get /space/t1-claude | grep -q "check the disks" && ok "the space page lists the chat" || fail "chats on the space page"
web_get /space/t1-claude | grep -q "chat-rename" && fail "the space page still offers to rename chats" || ok "and offers no hub-only rename"
hub touch -h -d '2 hours ago' "$dir/$cid.jsonl"
r=$(web_post /space/t1-claude/chat-rm --data-urlencode "csrf=$C" --data-urlencode "id=$cid")
case "$r" in *"ok=chat%20deleted"*) ok "an old chat deleted from the web";; *) fail "chat rm: $r";; esac
hub test -e "$dir/$cid.jsonl" && fail "the transcript is still there" || ok "its transcript is gone"
hub test -e /etc/shadow && ok "and nothing else was touched" || fail "/etc/shadow is gone"
hub rm -f "$dir/5b2e1d3f-1111-4222-8333-444455556666.jsonl"

say "new chats: in a one-conversation space, and not with Remote Control"
thorn chat new t1-claude | grep -q "window of its own" && ok "with Remote Control, a new chat runs in a window of its own" || fail "chat new in server mode"
sleep 2
hub tmux -S "/run/blackthorn/$k1/tmux.sock" list-windows -F '#{window_name}' | grep -q '^chat-' && ok "next to the Remote Control server" || fail "chat window"
hub grep -q -- "^--session-id [0-9a-f-]* --remote-control --remote-control-session-name-prefix t1-claude" "/var/lib/blackthorn/spaces/$k1/fake-claude.args" && ok "on Remote Control too, so it shows in the Claude app (under its own name)" || fail "chat window args: $(hub tail -3 "/var/lib/blackthorn/spaces/$k1/fake-claude.args")"
old=$(hub tail -1 "/var/lib/blackthorn/spaces/$k2/fake-claude.args" | grep -o -- '--session-id [0-9a-f-]*' | cut -d' ' -f2)
[ -n "$old" ] || old=$(hub tail -1 "/var/lib/blackthorn/spaces/$k2/fake-claude.args" | grep -o -- '--resume [0-9a-f-]*' | cut -d' ' -f2)
dir2="/var/lib/blackthorn/spaces/$k2/.claude/projects/-var-lib-blackthorn-spaces-$k2-work"
hub runuser -u "bt-$k2" -- sh -c "mkdir -p '$dir2' && echo '{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"the first chat\"}}' > '$dir2/$old.jsonl'"
thorn chat new t2-claude | grep -q "new chat" && ok "thorn chat new" || fail "thorn chat new"
thorn chat new t1-claude --name "web check" >/dev/null
sleep 2
hub grep -Eq -- "^--session-id [0-9a-f-]+ --name [0-9a-f]{8} web check --remote-control --remote-control-session-name-prefix t1-claude" "/var/lib/blackthorn/spaces/$k1/fake-claude.args" && ok "a named chat window: Claude gets the id's start and the name" || fail "named chat window: $(hub tail -2 "/var/lib/blackthorn/spaces/$k1/fake-claude.args")"
wid=$(hub grep -- " web check --remote-control" "/var/lib/blackthorn/spaces/$k1/fake-claude.args" | tail -1 | cut -d' ' -f2)
hub grep -q -- "--name ${wid%%-*} web check" "/var/lib/blackthorn/spaces/$k1/fake-claude.args" && ok "the start of its own id" || fail "id in the name"
hub runuser -u "bt-$k1" -- sh -c "echo '{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"web\"}}' > '$dir/$wid.jsonl'"
thorn chat ls t1-claude | grep -q "running, started from the hub" && ok "a chat started from the hub is listed as running" || fail "window chat in ls: $(thorn chat ls t1-claude)"
web_get /space/t1-claude | grep -q "/space/t1-claude/chat-stop" && ok "the space page offers to stop it" || fail "no Stop on the space page"
thorn chat stop t1-claude "${wid%%-*}" | grep -q "stopped chat" && ok "thorn chat stop" || fail "chat stop"
hub tmux -S "/run/blackthorn/$k1/tmux.sock" list-windows -F '#{window_name}' | grep -q "^chat-${wid%%-*}" && fail "its window is still there" || ok "its window is closed"
thorn chat open t1-claude "${wid%%-*}" >/dev/null && ok "and continued at once" || fail "continue after stop"
sleep 2
thorn chat rm t1-claude "${wid%%-*}" | grep -q "deleted chat" && ok "a running chat from the hub is stopped and deleted" || fail "rm of a window chat"
hub tmux -S "/run/blackthorn/$k1/tmux.sock" list-windows -F '#{window_name}' | grep -q "^chat-${wid%%-*}" && fail "its window survived the delete" || ok "its window closed with it"
hub test -e "$dir/$wid.jsonl" && fail "the window chat's transcript is still there" || ok "and its transcript is gone"

say "a chat on the web: read along, unlock, type, answer, files"
r=$(web_post /space/t1-claude/chat-new --data-urlencode "csrf=$C" --data-urlencode "title=web chat")
case "$r" in *"/space/t1-claude/claude/chat/"*"?ok=new%20chat"*) ok "a new chat opens its own page";; *) fail "chat-new redirect: $r";; esac
nid=$(echo "$r" | sed 's#.*/chat/\([0-9a-f-]*\).*#\1#')
sleep 2
web_get "/space/t1-claude/claude/chat/$nid" | grep -q "Type into chats from this browser" && ok "typing needs an unlock first" || fail "no unlock form: $(web_get "/space/t1-claude/claude/chat/$nid" | head -c 800)"
chat_post() { local a=$1; shift; admin curl -s -b /tmp/jar -c /tmp/jar --data-urlencode "csrf=$C" --data-urlencode "js=1" "$@" "http://$HUB:7180/space/t1-claude/claude/chat/$nid/$a"; }
chat_post send --data-urlencode "text=hi" | grep -q "may not type" && ok "a message is refused before the unlock" || fail "send without unlock"
r=$(web_post "/space/t1-claude/claude/chat/$nid/unlock" --data-urlencode "csrf=$C" --data-urlencode "password=$PASSWORD" --data-urlencode "code=000000")
case "$r" in *"err="*) ok "a wrong code does not unlock";; *) fail "unlock with a wrong code: $r";; esac
r=$(web_post "/space/t1-claude/claude/chat/$nid/unlock" --data-urlencode "csrf=$C" --data-urlencode "password=$PASSWORD" --data-urlencode "code=$(fresh_code $WEB_SECRET)")
case "$r" in *"ok=unlocked"*) ok "password and code unlock this browser";; *) fail "unlock: $r";; esac
admin grep -q bt_chat /tmp/jar && ok "kept in a cookie of its own" || fail "no chat cookie"
web_get "/space/t1-claude/claude/chat/$nid" | grep -q 'id="composer"' && ok "then the page offers a message box" || fail "no composer"
chat_post send --data-urlencode "text=check the \"disks\" & more" | grep -q '"ok":"sent"' && ok "a message sent from the web" || fail "send: $(chat_post send --data-urlencode 'text=x')"
sleep 2
feed=$(web_get "/space/t1-claude/claude/chat/$nid/feed")
echo "$feed" | grep -q 'check the &quot;disks&quot; &amp; more' && ok "it reached the chat, as typed" || fail "feed: $feed"
echo "$feed" | grep -q '<strong>heard</strong>' && ok "and Claude's answer reads as Markdown" || fail "answer in feed: $feed"
thorn chat send t1-claude "${nid%%-*}" ask | grep -q sent && ok "thorn chat send" || fail "thorn chat send"
# A new chat with its name and first message, as for Codex.
r=$(web_post /space/t1-claude/chat-new --data-urlencode "csrf=$C" --data-urlencode "title=named web" --data-urlencode "text=first words here")
case "$r" in *"/chat/"*"started%20with%20your%20message"*) ok "a new chat can start with a first message";; *) fail "chat-new with text: $r";; esac
fid=$(echo "$r" | sed 's#.*/chat/\([0-9a-f-]*\).*#\1#')
sleep 2
web_get "/space/t1-claude/claude/chat/$fid/feed" | grep -q "first words here" && ok "which reaches the chat" || fail "first message: $(web_get "/space/t1-claude/claude/chat/$fid/feed")"
thorn chat ls t1-claude | grep -q "  named web\|first words here" && ok "listed by its name, without its id's start" || fail "named chat in ls: $(thorn chat ls t1-claude)"
thorn chat new t1-claude --name "cli named" --message "cli words" | grep -q "sent the first message" && ok "thorn chat new --message" || fail "chat new --message"
web_get /chats | grep -q 'name="text"' && ok "the Chats page asks for a first message for Claude too" || fail "chats page message field"
sleep 2
feed=$(web_get "/space/t1-claude/claude/chat/$nid/feed")
echo "$feed" | grep -q '"state":"asking"' && ok "a question is seen" || fail "asking: $feed"
echo "$feed" | grep -q 'Do you want to proceed?' && ok "with its text" || fail "question text: $feed"
chat_post send --data-urlencode "text=yes" | grep -q "answer it first" && ok "nothing is typed while Claude asks" || fail "send while asking"
chat_post key --data-urlencode "key=7" | grep -q "not asking that" && ok "a choice it does not offer is refused" || fail "key 7"
chat_post key --data-urlencode "key=C-c" | grep -q "does not press" && ok "and so is any other key" || fail "key C-c"
chat_post key --data-urlencode "key=1" | grep -q '"ok":"pressed"' && ok "a choice pressed from the web" || fail "key 1"
sleep 2
web_get "/space/t1-claude/claude/chat/$nid/feed" | grep -q '"state":"idle"' && ok "and the question is gone" || fail "after the answer: $(web_get "/space/t1-claude/claude/chat/$nid/feed")"
web_get "/space/t1-claude/claude/chat/$nid/feed" | grep -q 'answered 1' && ok "Claude got that answer" || fail "answer not given"
r=$(chat_post chat-upload --data-urlencode "filename=../../evil name.txt" --data-urlencode "data=$(printf 'hello file' | base64)")
up=$(echo "$r" | sed -n 's/.*"data":"\([^"]*\)".*/\1/p')
case "$up" in .uploads/*-evil-name.txt) ok "a file saved for the chat, its name made safe";; *) fail "upload: $r";; esac
w="/var/lib/blackthorn/spaces/$k1/t1-claude"
[ "$(hub cat "$w/$up")" = "hello file" ] && ok "in the chat's folder" || fail "uploaded file: $(hub ls -la "$w/.uploads")"
[ "$(hub stat -c '%U %a' "$w/$up")" = "bt-$k1 600" ] && ok "owned by the space, private" || fail "upload owner: $(hub stat -c '%U %a' "$w/$up")"
web_get "/space/t1-claude/claude/chat/$nid" | grep -q 'data-cmd="/compact"' && ok "slash commands offered" || fail "no slash commands"
web_get "/space/t1-claude/claude/chat/$nid" | grep -q 'data-send="/effort xhigh"' && ok "and model and effort choices" || fail "no model menu"
chat_post send --data-urlencode "text=/model sonnet" | grep -q '"ok":"sent"' && sleep 1 && web_get "/space/t1-claude/claude/chat/$nid/feed?from=0" | grep -q '/model sonnet' && ok "a model chosen is sent as /model" || fail "/model not sent"
web_get /account | grep -q "may type into chats" && ok "the unlock is listed with the logins" || fail "unlock not on the account page"
web_get "/space/t1-claude/claude/chat/0000aaaa/feed" | grep -q '"error"' && ok "an unknown chat is an error" || fail "unknown chat feed"
# A dialog of Claude Code's own stands over its input line.
thorn chat send t1-claude "${nid%%-*}" dialog >/dev/null; sleep 1
feed=$(web_get "/space/t1-claude/claude/chat/$nid/feed")
echo "$feed" | grep -q '"state":"asking"' && echo "$feed" | grep -q 'Teach auto mode' && ok "a dialog over the input line is a question too" || fail "dialog: $feed"
chat_post send --data-urlencode "text=lost words" | grep -q "answer it first" && ok "and nothing is typed under it" || fail "send under a dialog"
web_get "/space/t1-claude" | grep -q 'class="badge warn">waiting for you' && ok "the space's page says the chat waits for you" || fail "no waiting badge: $(web_get /space/t1-claude | grep -o '<li class="chat">.\{0,600\}' | head -c 1500)"
chat_post key --data-urlencode "key=2" | grep -q '"ok":"pressed"' && ok "its choice is pressed from the web" || fail "dialog key"
sleep 1
web_get "/space/t1-claude/claude/chat/$nid/feed" | grep -q 'dialog answered 2' && ok "and reaches Claude" || fail "dialog answer: $(web_get "/space/t1-claude/claude/chat/$nid/feed")"
# Claude Code that does not take a message: said so, not recorded as sent.
thorn chat send t1-claude "${nid%%-*}" deaf >/dev/null; sleep 1
r=$(chat_post send --data-urlencode "text=unheard words")
echo "$r" | grep -q "did not take the message" && ok "a message Claude did not take is reported" || fail "unheard: $r"
thorn log t1-claude | grep -q "unheard words" && fail "it was logged as sent" || ok "and is not logged as sent"
thorn chat stop t1-claude "${nid%%-*}" >/dev/null
# A chat's window no word was said in for long is closed, when the hub is set to.
has_window() { hub runuser -u "bt-$k1" -- tmux -S "/run/blackthorn/$k1/tmux.sock" list-windows -F '#{window_name}' | grep -q "^chat-${fid%%-*}"; }
has_window || fail "the chat $fid has no window to begin with"
thorn config set keep.chat_idle_hours 2 >/dev/null
hub grep -q "chat_idle_hours = 2" /etc/blackthorn/config.toml && ok "thorn config set keep.chat_idle_hours" || fail "keep in config: $(hub cat /etc/blackthorn/config.toml)"
thorn _tick >/dev/null 2>&1
has_window && ok "a chat used lately keeps its window" || fail "a fresh chat was closed"
hub sh -c "touch -d '3 hours ago' /var/lib/blackthorn/spaces/$k1/.claude/projects/*/$fid.jsonl"
out=$(thorn _tick 2>&1)
# (The hub's own timer may have been the tick that closed it.)
for _ in $(seq 15); do has_window || break; sleep 1; done
has_window && fail "idle chat: $out" || ok "one idle for longer is closed by the tick"
thorn chat ls t1-claude | grep -q "named web\|first words here" && ok "and stays in the list" || fail "closed chat left the list: $(thorn chat ls t1-claude)"
thorn log t1-claude | grep -q "the hub.*closed its window after 2 hours" && ok "and the space's log says so" || fail "idle close not logged: $(thorn log t1-claude | tail -4)"
thorn config set keep.chat_idle_hours 0 >/dev/null
hub grep -q "chat_idle_hours" /etc/blackthorn/config.toml && fail "0 stayed in the config file" || ok "set back to never, it leaves the config file"
# What deleted spaces left, and files sent to chats, go after the days set.
hub sh -c "mkdir -p -m 700 /var/lib/blackthorn/archive/old-space-0000 /var/lib/blackthorn/archive/new-space-0000 && touch -d '9 days ago' /var/lib/blackthorn/archive/old-space-0000"
hub runuser -u "bt-$k1" -- sh -c "cd '$w/.uploads' && touch -d '9 days ago' 1-old.txt && touch 2-new.txt"
thorn config set keep.archive_days 7 >/dev/null; thorn config set keep.upload_days 7 >/dev/null
hub rm -f /var/lib/blackthorn/cleared.stamp
out=$(thorn _tick 2>&1)
hub test -e /var/lib/blackthorn/archive/old-space-0000 && fail "an old archive stayed: $out" || ok "what a deleted space left goes after its days"
hub test -d /var/lib/blackthorn/archive/new-space-0000 && ok "a newer one stays" || fail "a new archive went"
hub test -e "$w/.uploads/1-old.txt" && fail "an old upload stayed" || ok "and so do files sent to chats"
hub test -e "$w/.uploads/2-new.txt" && hub test -e "$w/$up" && ok "newer ones stay" || fail "new uploads went: $(hub ls -la "$w/.uploads")"
hub rm -rf /var/lib/blackthorn/archive/new-space-0000
thorn config set keep.archive_days 0 >/dev/null; thorn config set keep.upload_days 0 >/dev/null
web_get "/space/t1-claude/claude/chat/$nid/feed?from=0" | grep -qF 'class=\"by\">frakw<' && ok "a message from the web shows who sent it" || fail "no sender: $(web_get "/space/t1-claude/claude/chat/$nid/feed?from=0" | head -c 400)"
thorn log t1-claude | grep -q "frakw sent: check the" && ok "and the space's log records it" || fail "log: $(thorn log t1-claude | tail -5)"
thorn log t1-claude | grep -q 'frakw: answered' && ok "with the answers pressed" || fail "answer not logged"

say "sharing a space with another account"
thorn web user ls | grep -q "^frakw  hub admin" && ok "the first account is a hub admin" || fail "first admin: $(thorn web user ls)"
PAT_SECRET=KRSXG5CTMVRXEZLUKRSXG5CTMVRXEZLU
printf '%s\n%s\n' "$PASSWORD" "$(hub /usr/local/bin/thorn _totp $PAT_SECRET)" \
  | thorni web user add pat --totp-secret "$PAT_SECRET" | grep -q "account pat added" && ok "a second account" || fail "second account"
thorn web user ls | grep -q "^pat  hub admin" && fail "a new account is a hub admin" || ok "not a hub admin"
pat_get() { admin curl -s -b /tmp/jar3 -c /tmp/jar3 "http://$HUB:7180$1"; }
pat_post() { local path=$1; shift; admin curl -s -S -o /dev/null -w "%{redirect_url}" -b /tmp/jar3 -c /tmp/jar3 "$@" "http://$HUB:7180$path"; }
admin rm -f /tmp/jar3
pat_post /login --data-urlencode "user=pat" --data-urlencode "password=$PASSWORD" --data-urlencode "code=$(fresh_code $PAT_SECRET)" >/dev/null
PC=$(pat_get / | grep -o 'name="csrf" value="[0-9a-f]*"' | head -1 | cut -d'"' -f4)
[ -n "$PC" ] && ok "it logs in" || fail "pat login"
pat_get /spaces | grep -q "t1-claude" && fail "it sees a space not shared with it" || ok "and sees no space"
pat_get /map.svg | grep -q "t2-claude" && fail "the map shows it other spaces" || ok "nor on the map"
pat_get /settings | grep -q "only a hub admin" && ok "settings are for hub admins" || fail "settings for pat: $(pat_get /settings | head -c 300)"
pat_get / | grep -q 'href="/hosts"' && fail "the menu offers Machines" || ok "and the menu leaves them out"
thorn share t1-claude pat view | grep -q "shared with pat: view" && ok "thorn share ... view" || fail "share view"
pat_get /spaces | grep -q "t1-claude" && ok "now it sees that space" || fail "shared space not listed"
pat_get "/space/t1-claude/claude/chat/$nid/feed?from=0" | grep -q 'check the' && ok "and reads its chats" || fail "view chat"
pat_get "/space/t1-claude/claude/chat/$nid" | grep -q 'needs <b>use</b>' && ok "without a message box" || fail "composer for a viewer"
r=$(pat_post /space/t1-claude/restart --data-urlencode "csrf=$PC")
case "$r" in *"that%20needs%20use"*) ok "it may not restart the space";; *) fail "viewer restart: $r";; esac
thorn share t1-claude pat use >/dev/null
r=$(pat_post /space/t1-claude/chat-new --data-urlencode "csrf=$PC" --data-urlencode "title=pat chat")
case "$r" in *"/chat/"*) ok "with use, it starts a chat";; *) fail "pat chat-new: $r";; esac
pid=$(echo "$r" | sed 's#.*/chat/\([0-9a-f-]*\).*#\1#')
sleep 2
pat_post "/space/t1-claude/claude/chat/$pid/unlock" --data-urlencode "csrf=$PC" --data-urlencode "password=$PASSWORD" --data-urlencode "code=$(fresh_code $PAT_SECRET)" >/dev/null
admin curl -s -b /tmp/jar3 -c /tmp/jar3 --data-urlencode "csrf=$PC" --data-urlencode "js=1" --data-urlencode "text=hello from pat" "http://$HUB:7180/space/t1-claude/claude/chat/$pid/send" | grep -q '"ok":"sent"' && ok "and types into it" || fail "pat send"
sleep 2
thorn log t1-claude | grep -q "pat sent: hello from pat" && ok "recorded as sent by pat" || fail "pat's message not recorded: $(thorn log t1-claude | tail -3)"
r=$(pat_post /space/t1-claude/rm --data-urlencode "csrf=$PC" --data-urlencode "code=$(fresh_code $PAT_SECRET)")
case "$r" in *"that%20needs%20manage"*) ok "it may not delete the space";; *) fail "user rm: $r";; esac
thorn chat stop t1-claude "${pid%%-*}" >/dev/null
r=$(web_post /space/t1-claude/share --data-urlencode "csrf=$C" --data-urlencode "account=pat" --data-urlencode "level=none" --data-urlencode "code=$(fresh_code $WEB_SECRET)")
case "$r" in *"no%20longer%20shared"*) ok "sharing stopped from the web";; *) fail "web unshare: $r";; esac
pat_get /spaces | grep -q "t1-claude" && fail "still listed after unsharing" || ok "and the space is gone from its list"
thorn owner t1-claude pat | grep -q "belongs to pat" && ok "thorn owner" || fail "owner"
pat_get /space/t1-claude | grep -q 'id="sharing"' && ok "the owner manages it, sharing included" || fail "owner page"
thorn owner t1-claude --hub >/dev/null
thorn web user rm pat >/dev/null
hub grep -q '"pat"\|pat = \|owner = "pat"' /var/lib/blackthorn/state.toml && fail "the removed account still has shares" || ok "a removed account keeps no shares"
big=6b1e0c2e-1111-4222-8333-444455556666
hub runuser -u "bt-$k1" -- sh -c "echo '{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"first of many\"}}' > '$dir/$big.jsonl'; yes '{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"$(printf '%01000d' 0)\"}]}}' | head -n 6000 >> '$dir/$big.jsonl'"
page=$(web_get "/space/t1-claude/claude/chat/$big")
echo "$page" | grep -q 'id="chat-older"' && ok "a long chat offers its earlier messages" || fail "no Load earlier: $(echo "$page" | head -c 600)"
echo "$page" | grep -q "first of many" && fail "the whole long chat was sent" || ok "without sending them all at once"
st=$(echo "$page" | sed -n 's/.*id="chat-older" data-start="\([0-9]*\)".*/\1/p')
more=$(web_get "/space/t1-claude/claude/chat/$big/feed?before=$st")
echo "$more" | grep -q "first of many" && echo "$more" | grep -q '"cut":false' && ok "and loads them when asked" || fail "earlier: $(echo "$more" | head -c 300)"
hub rm -f "$dir/$big.jsonl"
sleep 3
a=$(hub tail -1 "/var/lib/blackthorn/spaces/$k2/fake-claude.args")
case "$a" in "--session-id $old"*) fail "still the old chat: $a";; --session-id*) ok "restarted into a new conversation";; *) fail "chat new: $a";; esac
r=$(web_post /space/t2-claude/chat-open --data-urlencode "csrf=$C" --data-urlencode "id=$old")
case "$r" in *"ok=back%20in%20that%20chat"*) ok "continued the earlier chat from the web";; *) fail "chat open: $r";; esac
sleep 3
hub tail -1 "/var/lib/blackthorn/spaces/$k2/fake-claude.args" | grep -q -- "^--resume $old" && ok "resumed it" || fail "resume: $(hub tail -1 "/var/lib/blackthorn/spaces/$k2/fake-claude.args")"
expect_reach 20 t2-claude t2 ok

say "renames ask for a code: machine and account"
r=$(web_post /host/t2/rename --data-urlencode "csrf=$C" --data-urlencode "new=t2b" --data-urlencode "code=$(fresh_code $WEB_SECRET)")
case "$r" in *"/host/t2b?ok="*) ok "machine renamed from the web";; *) fail "host rename: $r";; esac
hub grep -q "^Host t2b" "/var/lib/blackthorn/spaces/$k2/.ssh/config" && ok "its space reaches it by the new name" || fail "ssh config after host rename"
hub test -f /etc/blackthorn/keys/t2b && ok "its key moved along" || fail "key after host rename"
thorn host rename t2b t2 | grep -q "is now t2" && ok "thorn host rename" || fail "thorn host rename"
expect_reach 20 t2-claude t2 ok
r=$(web_post /account/rename --data-urlencode "csrf=$C" --data-urlencode "new=frakw-2" --data-urlencode "code=$(fresh_code $WEB_SECRET)")
case "$r" in *"ok=you%20are%20now%20frakw-2"*) ok "account renamed from the web";; *) fail "account rename: $r";; esac
web_get /account | grep -q "Account frakw-2" && ok "and still logged in under the new name" || fail "session after account rename"
thorn web user rename frakw-2 frakw | grep -q "is now frakw" && ok "thorn web user rename" || fail "thorn web user rename"
admin rm -f /tmp/jar
r=$(web_post /login --data-urlencode "user=frakw" --data-urlencode "password=$PASSWORD" --data-urlencode "code=$(fresh_code $WEB_SECRET)")
[ "$r" = "http://$HUB:7180/" ] && ok "log in again under the old name" || fail "login after rename: $r"
C=$(csrf)

say "logins: listed, kept across restarts, ended from the account page"
exp=$(admin awk '$6 == "bt_session" { print $5 }' /tmp/jar)
[ "${exp:-0}" -gt $(( $(date +%s) + 20 * 3600 )) ] && ok "the login cookie lasts a day" || fail "cookie expiry: $exp"
tok=$(admin awk '$6 == "bt_session" { print $7 }' /tmp/jar)
hub stat -c %a /var/lib/blackthorn/web-sessions.json | grep -q 600 && ok "logins are kept root-only" || fail "web-sessions.json mode"
hub grep -q "$tok" /var/lib/blackthorn/web-sessions.json && fail "the file holds a token" || ok "without their tokens"
web_get /account | grep -q "this browser" && ok "the account page lists this login" || fail "logins card: $(web_get /account | grep -o 'id="sessions".*' | head -c 600)"
admin rm -f /tmp/jar2
admin curl -s -o /dev/null -c /tmp/jar2 -A "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1" --data-urlencode "user=frakw" --data-urlencode "password=$PASSWORD" --data-urlencode "code=$(fresh_code $WEB_SECRET)" "http://$HUB:7180/login"
web_get /account | grep -q "Safari 18 on iOS" && ok "and another, by its browser and system" || fail "phone login not listed"
hub systemctl restart blackthorn-api
sleep 1
web_get /account | grep -q "Account frakw" && ok "logins survive a restart of the API" || fail "logged out by a restart"
r=$(web_post /account/session-end-others --data-urlencode "csrf=$C")
case "$r" in *"ok=every%20other"*) ok "every other login ended";; *) fail "end others: $r";; esac
[ "$(admin curl -s -o /dev/null -w '%{redirect_url}' -b /tmp/jar2 "http://$HUB:7180/")" = "http://$HUB:7180/login" ] && ok "that browser is logged out" || fail "other login still works"
web_get /account | grep -q "Account frakw" && ok "this one is not" || fail "ended our own login"
thorn config set web.session_hours 0 2>&1 | grep -q "1 to 720" && ok "a login lifetime out of range is refused" || fail "session_hours 0"
thorn config set web.session_hours 48 >/dev/null && thorn config show | grep -q "web.session_hours.*48" && ok "the login lifetime is a setting" || fail "session_hours: $(thorn config show | grep session)"
thorn config set web.session_hours 24 >/dev/null
thorn config set web.idle_minutes 0 2>&1 | grep -q "1 to 1440" && ok "an idle time out of range is refused" || fail "idle_minutes 0"
thorn config set web.idle_logout false >/dev/null && thorn config show | grep -q "web.idle_logout = false" && ok "logging out when idle can be turned off" || fail "idle_logout"
thorn config set web.idle_logout true >/dev/null
thorn firewall show | grep -Eq "dport (\{ )?5252( \})? counter.*drop" && ok "Tailscale's web interface is closed in the firewall while off" || fail "5252 not closed: $(thorn firewall show | grep -n 5252)"

say "notifications to an ntfy server"
docker exec -d "$P-admin" sh -c "while true; do printf 'HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n' | nc -N -l 8099 >> /tmp/ntfy.req; done"
sleep 1
thorn notify set "http://$ADMIN:8099/bt-e2e-topic" | grep -q "notifications go to" && ok "thorn notify set" || fail "notify set"
hub stat -c %a /etc/blackthorn/notify.toml | grep -q 600 && ok "the topic is kept root-only" || fail "notify.toml mode"
web_get /settings | grep -q "bt-e2e-topic" && ok "the settings page shows where they go" || fail "notify card"
r=$(web_post /notify/test --data-urlencode "csrf=$C")
case "$r" in *"ok=test%20sent"*) ok "a test sent from the web";; *) fail "notify test: $r";; esac
got=""
for _ in $(seq 10); do admin grep -q "Notifications work." /tmp/ntfy.req && { got=1; break; }; sleep 0.5; done
[ -n "$got" ] && ok "the ntfy server got it" || fail "ntfy request: $(admin cat /tmp/ntfy.req)"
tcp_open "$P-t1" "$HUB" 22 || true
got=""
for _ in $(seq 75); do admin grep -q "machine t1 ($T1) tried to connect to the hub" /tmp/ntfy.req && { got=1; break; }; sleep 1; done
[ -n "$got" ] && ok "a managed machine trying to connect back is reported" || fail "connect-back notification: $(admin cat /tmp/ntfy.req)"
thorn notify off | grep -q off && ok "thorn notify off" || fail "notify off"

say "Remote Control off and on again"
thorn remote t1-claude off | grep -q "Remote Control off" && ok "thorn remote off" || fail "thorn remote off"
sleep 3
a=$(hub tail -1 "/var/lib/blackthorn/spaces/$k1/fake-claude.args")
case "$a" in --session-id*|--resume*) case "$a" in *remote-control*) fail "still Remote Control: $a";; *) ok "off: one local conversation, no Remote Control";; esac;; *) fail "remote off: $a";; esac
web_get /space/t1-claude | grep -q "local only" && ok "the space page says local only" || fail "local only badge"
thorn claude remote t1-claude | grep -q "Remote Control off, only from the hub" && ok "thorn claude remote tells how it stands" || fail "claude remote status: $(thorn claude remote t1-claude 2>&1)"
thorn ls | grep "^t1-claude " | grep -q "local only" && ok "thorn ls says local only" || fail "ls local only: $(thorn ls)"
page=$(web_get /space/t1-claude)
echo "$page" | grep -q '<section class="card" id="claude-app"><h2>Claude app</h2><p>Remote Control is off' && ok "its Claude app card is Claude's own setting" || fail "claude app card"
r=$(web_post /space/t1-claude/remote --data-urlencode "csrf=$C" --data-urlencode "on=on")
case "$r" in *"ok=Remote%20Control%20on"*"#claude-app"*) ok "turned on again from the web, back at its card";; *) fail "remote on: $r";; esac
sleep 3
hub tail -1 "/var/lib/blackthorn/spaces/$k1/fake-claude.args" | grep -q -- '^remote-control --no-create-session-in-dir' && ok "back in server mode" || fail "server mode again"
thorn claude remote t1-claude | grep -q "Remote Control on; the Claude app and claude.ai/code list it as t1-claude" && ok "thorn claude remote says on" || fail "claude remote on: $(thorn claude remote t1-claude 2>&1)"
thorn ls | grep "^t1-claude " | grep -q "claude app: t1-claude" && ok "thorn ls names the Claude app" || fail "ls claude app: $(thorn ls)"
expect_reach 20 t1-claude t1 ok

say "account: password and authenticator from the web"
web_get /account | grep -q "Change password" && ok "the account page" || fail "account page"
NEWPW='a different horse battery'
code=$(fresh_code $WEB_SECRET)
r=$(web_post /account/password --data-urlencode "csrf=$C" --data-urlencode "current=$PASSWORD" --data-urlencode "new=$NEWPW" --data-urlencode "again=$NEWPW" --data-urlencode "code=$code")
case "$r" in *"ok=password%20changed"*) ok "password changed from the web"; PASSWORD=$NEWPW;; *) fail "password change: $r";; esac
code=$(fresh_code $WEB_SECRET)
page=$(admin curl -s -b /tmp/jar -c /tmp/jar --data-urlencode "csrf=$C" --data-urlencode "code=$code" "http://$HUB:7180/account/totp-begin")
NEW=$(echo "$page" | grep -o 'id="totpkey">[A-Z2-7]*' | cut -d'>' -f2)
echo "$page" | grep -q 'class="qr"><svg' && [ -n "$NEW" ] && ok "a new authenticator, as a QR code and a key" || fail "totp begin: $(echo "$page" | head -c 300)"
page=$(admin curl -s -b /tmp/jar -c /tmp/jar --data-urlencode "csrf=$C" --data-urlencode "code=000000" "http://$HUB:7180/account/totp-finish")
echo "$page" | grep -q "does not match" && ok "a wrong code does not switch it" || fail "totp finish with a wrong code"
page=$(admin curl -s -b /tmp/jar -c /tmp/jar --data-urlencode "csrf=$C" --data-urlencode "code=$(admin oathtool --totp -b "$NEW")" "http://$HUB:7180/account/totp-finish")
echo "$page" | grep -q "New authenticator confirmed" && ok "switched once a code from the new one matched" || fail "totp finish"
WEB_SECRET=$NEW
admin rm -f /tmp/jar2
r=$(admin curl -s -o /dev/null -w "%{redirect_url}" -c /tmp/jar2 --data-urlencode "user=frakw" --data-urlencode "password=$PASSWORD" --data-urlencode "code=$(fresh_code $WEB_SECRET)" "http://$HUB:7180/login")
[ "$r" = "http://$HUB:7180/" ] && ok "log in with the new password and authenticator" || fail "login after changes: $r"
web_get /settings | grep -q 'id="update"' && ok "the settings page has the update card" || fail "update card"

say "block cuts a machine off now, and lifts itself"
thorn host block t1 --for 70s --reason test >/dev/null
expect_reach 10 t1-claude t1 FAIL
n=$(hub env SSH_AUTH_SOCK="/run/blackthorn-agent/$k1/agent.sock" ssh-add -L 2>/dev/null | grep -c ssh- || true)
[ "$n" = 0 ] && ok "key taken out of t1-claude's agent while blocked" || fail "key taken out of t1-claude's agent while blocked"
r=$(hub runuser -u "bt-$k1" -- ssh -o ConnectTimeout=5 t1 true 2>&1 || true)
echo "$r" | grep -q "blocked-by-the-administrator" && ok "ssh t1 says why it does not connect" || fail "blocked ssh: $r"
hub grep -q "^- \`t1\`: blocked by the administrator" "/var/lib/blackthorn/spaces/$k1/t1-claude/CLAUDE.md" && ok "and its instructions too" || fail "blocked CLAUDE.md: $(hub cat "/var/lib/blackthorn/spaces/$k1/t1-claude/CLAUDE.md")"
echo "   waiting for the block to expire (tick runs every minute)..."
expect_reach 150 t1-claude t1 ok

say "rename keeps the space and restarts with the new Remote Control name"
thorn rename t1-claude t1-main >/dev/null
sleep 3
hub tail -1 "/var/lib/blackthorn/spaces/$k1/fake-claude.args" | grep -q -- '--remote-control-session-name-prefix t1-main' && ok "t1-main restarted with the new name" || fail "t1-main restarted with the new name"
hub test -f "/var/lib/blackthorn/spaces/$k1/t1-main/CLAUDE.md" && ! hub test -e "/var/lib/blackthorn/spaces/$k1/t1-claude" && ok "its folder moved along (the Claude app lists it by that name)" || fail "folder after rename"
thorn rename t1-main t1-main --rc-name ops-box >/dev/null
sleep 3
hub test -d "/var/lib/blackthorn/spaces/$k1/ops-box" && hub tail -1 "/var/lib/blackthorn/spaces/$k1/fake-claude.args" | grep -q -- '--remote-control-session-name-prefix ops-box' && ok "a Remote Control name of its own" || fail "rc-name rename"
expect_reach 20 t1-main t1 ok
expect_reach 15 t1-main t1 ok

say "SSH two-factor: undone automatically unless confirmed"
admin cat /root/.ssh/id_ed25519.pub | hubi sh -c 'cat > /home/admin/.ssh/authorized_keys; chown admin:admin /home/admin/.ssh/authorized_keys; chmod 600 /home/admin/.ssh/authorized_keys'
SSHO="-o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o ConnectTimeout=5"
admin ssh $SSHO -o BatchMode=yes "admin@$HUB" true && ok "admin logs in with a key before" || fail "admin logs in with a key before"
hub /usr/local/bin/thorn _totp $SSH_SECRET | thorni harden ssh --totp --user admin --rollback-after 20s --totp-secret $SSH_SECRET >/dev/null
if admin ssh $SSHO -o BatchMode=yes "admin@$HUB" true 2>/dev/null; then fail "key alone still works"; else ok "a key alone is no longer enough"; fi
admin sh -c "printf '#!/bin/sh\noathtool --totp -b $SSH_SECRET\n' > /tmp/askpass; chmod +x /tmp/askpass"
admin env SSH_ASKPASS=/tmp/askpass SSH_ASKPASS_REQUIRE=force DISPLAY=x ssh $SSHO "admin@$HUB" true </dev/null && ok "key + TOTP code logs in" || fail "key + TOTP code logs in"
echo "   not confirming; waiting for the automatic undo..."
sleep 25
admin ssh $SSHO -o BatchMode=yes "admin@$HUB" true && ok "unconfirmed change was undone: key alone works again" || fail "unconfirmed change was undone: key alone works again"
hub /usr/local/bin/thorn _totp $SSH_SECRET | thorni harden ssh --totp --user admin --totp-secret $SSH_SECRET >/dev/null
thorn harden confirm >/dev/null
sleep 2
hub test -f /etc/ssh/sshd_config.d/10-blackthorn.conf && ok "confirmed change stays" || fail "confirmed change stays"
thorn harden undo >/dev/null

say "HTTPS with your own certificate"
hub sh -c 'cd /root && openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 2 -subj /CN=hub.test -addext subjectAltName=DNS:hub.test -keyout key.pem -out cert.pem 2>/dev/null'
thorn web https --cert /root/cert.pem --key /root/key.pem --name hub.test | grep -q "https://hub.test:7180/" && ok "thorn web https" || fail "web https"
for _ in $(seq 20); do admin curl -sk --resolve "hub.test:7180:$HUB" -o /dev/null "https://hub.test:7180/login" && break; sleep 0.5; done
admin curl -sk --resolve "hub.test:7180:$HUB" "https://hub.test:7180/login" | grep -q "Log in with a passkey" && ok "the web UI speaks HTTPS and offers passkeys" || fail "https login page"
r=$(admin curl -sk --resolve "hub.test:7180:$HUB" -D - -o /dev/null --data-urlencode "user=frakw" --data-urlencode "password=$PASSWORD" --data-urlencode "code=$(fresh_code $WEB_SECRET)" "https://hub.test:7180/login")
echo "$r" | grep -qi "set-cookie: bt_session=.*; Secure" && ok "the session cookie is Secure" || fail "secure cookie: $r"
r=$(admin curl -sk --resolve "hub.test:7180:$HUB" --data-urlencode "purpose=login" "https://hub.test:7180/passkey/begin")
echo "$r" | grep -q '"rp_id":"hub.test"' && ok "a passkey challenge for hub.test" || fail "passkey begin: $r"
admin curl -s -m 5 "http://$HUB:7180/login" >/dev/null 2>&1 && fail "plain HTTP still answers" || ok "no plain HTTP any more"
thorn web https --off | grep -q "plain HTTP" && ok "thorn web https --off" || fail "https off"
for _ in $(seq 20); do admin curl -s -o /dev/null "http://$HUB:7180/login" && break; sleep 0.5; done

say "reboot: everything comes back by itself"
docker restart "$P-hub" >/dev/null
for _ in $(seq 40); do
  hub systemctl is-system-running 2>/dev/null | grep -qE 'running|degraded' && break
  sleep 1
done
hub nft list table inet blackthorn >/dev/null && ok "firewall loaded after reboot" || fail "firewall loaded after reboot"
hub sh -c ": > /var/lib/blackthorn/spaces/$k1/reach.log"
expect_reach 30 t1-main t1 ok
expect_reach 10 t1-main t2 FAIL
expect_reach 20 t2-claude t2 ok
for _ in $(seq 20); do tcp_open "$P-admin" "$HUB" 7180 && break; sleep 1; done
admin curl -s -o /dev/null -w '%{http_code}' "http://$HUB:7180/login" | grep -q 200 && ok "web UI back after reboot" || fail "web UI back after reboot"

say "logins of each space's own on t1; root for a time"
# blackthorn reaches t1 as alice, who has no sudo: the printed script, run
# there as root, also lets blackthorn's key in as root.
# Its sshd lets only some groups in, as OpenMediaVault's does (_ssh).
docker exec "$P-t1" sh -c 'getent group _ssh >/dev/null || groupadd _ssh; sed -i "1i AllowGroups root alice _ssh" /etc/ssh/sshd_config'
out=$(thorn host setup t1 --print 2>/dev/null | docker exec -i "$P-t1" sh 2>&1)
echo "$out" | grep -q "bt: done" && ok "the printed setup script ran on t1" || fail "setup script: $out"
out=$(thorn host setup t1 --verify 2>&1)
echo "$out" | grep -q "is set up" && ok "thorn host setup --verify" || fail "setup verify: $out"
echo "$out" | grep -q "put in group _ssh" && docker exec "$P-t1" id -nG "bt-$k1" | grep -qw _ssh && ok "sshd lets only some groups in: the space's logins were put in _ssh" || fail "AllowGroups: $out"
docker exec "$P-t1" sh -c 'sed -i "/^AllowGroups root alice _ssh/d" /etc/ssh/sshd_config && kill -HUP "$(cat /run/sshd.pid)"'
thorn host ls | grep "^t1 " | grep -q "their own" && ok "host ls: spaces there have logins of their own" || fail "host ls: $(thorn host ls)"
thorn host ls | grep "^t1 " | grep -q " root " && ok "blackthorn itself now logs in to t1 as root" || fail "host ls login: $(thorn host ls)"
docker exec "$P-t1" grep -q 'command="/usr/local/libexec/blackthorn-ssh"' /root/.ssh/authorized_keys && ok "blackthorn's key logs its commands on t1" || fail "root key line"
docker exec "$P-t1" test -f "/etc/ssh/blackthorn/principals/bt-$k1" && docker exec "$P-t1" test -f "/etc/ssh/blackthorn/principals/bt-$k1-ro" && ok "t1-main got its two logins, for certificates" || fail "t1-main's principals: $(docker exec "$P-t1" ls -R /etc/ssh/blackthorn 2>&1)"
[ "$(docker exec "$P-t1" stat -c %U "/etc/ssh/blackthorn/principals/bt-$k1")" = root ] && ok "their lines are root's" || fail "principals owner"
docker exec "$P-t1" test -e "/etc/ssh/blackthorn/bt-$k1" && fail "a key line stayed beside the principals" || ok "and no key line of theirs is left"
docker exec "$P-t1" grep -q "^ssh-ed25519 " /etc/ssh/blackthorn/ca.pub && ok "t1 trusts blackthorn's CA" || fail "t1 ca.pub"
docker exec "$P-t1" sshd -T 2>/dev/null | grep -qi "^trustedusercakeys /etc/ssh/blackthorn/ca.pub" && ok "and its sshd uses it" || fail "t1 sshd CA"
thorn ca status | grep "trusted by" | grep -q t1 && ok "thorn ca status lists t1" || fail "ca status: $(thorn ca status)"
hub grep -q "User bt-$k1" "/var/lib/blackthorn/spaces/$k1/.ssh/config" && ok "t1-main logs in as its own user" || fail "t1-main ssh config: $(hub cat /var/lib/blackthorn/spaces/$k1/.ssh/config)"
certs_of() { hub sh -c "SSH_AUTH_SOCK=/run/blackthorn-agent/$1/agent.sock ssh-add -L | grep cert-v01 > /tmp/cert-$1.pub; ssh-keygen -L -f /tmp/cert-$1.pub"; }
c=$(certs_of "$k1")
echo "$c" | grep -q "space-$k1-" && ok "its agent holds a certificate for its user login" || fail "t1-main cert: $c"
echo "$c" | grep -q "source-address" && ok "usable only from the hub" || fail "cert source-address: $c"
hub grep -q "space-$k1" /var/log/blackthorn/certs.log && ok "and the hub logs it" || fail "certs.log: $(hub tail -3 /var/log/blackthorn/certs.log 2>&1)"
hub test -f "/run/blackthorn-certs/space-$k1" && ok "its key is in memory (/run)" || fail "space key in /run"
[ "$(hub runuser -u "bt-$k1" -- ssh t1 id -un 2>/dev/null)" = "bt-$k1" ] && ok "ssh t1 is bt-$k1" || fail "t1-main login: $(hub runuser -u "bt-$k1" -- ssh t1 id -un 2>&1)"
[ "$(docker exec "$P-t1" stat -c %U /srv/t1-main)" = "bt-$k1" ] && ok "/srv/t1-main is its own" || fail "/srv/t1-main owner"
hub runuser -u "bt-$k1" -- ssh t1 'touch /srv/t1-main/x' && ok "it writes there" || fail "write to /srv/t1-main"
if hub runuser -u "bt-$k1" -- ssh t1 'sudo -n true' 2>/dev/null; then fail "a user login can use sudo"; else ok "a user login has no sudo"; fi
if hub runuser -u "bt-$k1" -- ssh t1 'touch /etc/x' 2>/dev/null; then fail "a user login wrote to /etc"; else ok "nor writes outside its own"; fi
hub grep -q "/srv/t1-main" "/var/lib/blackthorn/spaces/$k1/ops-box/CLAUDE.md" && ok "its instructions point to its folder" || fail "CLAUDE.md srv: $(hub ls /var/lib/blackthorn/spaces/$k1)"
hub systemd-tmpfiles --clean /etc/tmpfiles.d/blackthorn.conf && ok "systemd-tmpfiles takes the age limit of the spaces' copies" || fail "tmpfiles: $(hub systemd-tmpfiles --clean /etc/tmpfiles.d/blackthorn.conf 2>&1)"

out=$(thorn new t1 --name t1-dev 2>&1)
echo "$out" | grep -q "logs in as root" && ok "a new space has root by default" || fail "default root: $(echo "$out" | tr '\n' '|')"
echo "$out" | grep -q "UTC, then logs in as user" && ok "for a time, then user" || fail "default root time: $out"
kd=$(key_of t1-dev)
echo good-code | thorni login t1-dev >/dev/null
docker exec "$P-t1" test -f "/etc/sudoers.d/bt-$kd-root" && ok "its sudo rule is on t1" || fail "no sudo rule"
[ "$(hub runuser -u "bt-$kd" -- ssh t1 'sudo -n id -u' 2>/dev/null)" = 0 ] && ok "root through sudo on its own login" || fail "root: $(hub runuser -u "bt-$kd" -- ssh t1 'sudo -n id -u' 2>&1)"
thorn ls | grep "^t1-dev " | grep -q "root (" && ok "thorn ls shows root and its time" || fail "ls root: $(thorn ls)"
thorn root t1-dev --off | grep -q "no root" && ok "thorn root --off" || fail "root off"
docker exec "$P-t1" test -e "/etc/sudoers.d/bt-$kd-root" && fail "the sudo rule stayed" || ok "its sudo rule is gone"
if hub runuser -u "bt-$kd" -- ssh t1 'sudo -n true' 2>/dev/null; then fail "sudo still works"; else ok "and sudo no longer works"; fi
thorn access t1-dev read-only | grep -q "now logs in to t1 as read-only" && ok "thorn access read-only, at once" || fail "access ro"
[ "$(hub runuser -u "bt-$kd" -- ssh t1 id -un 2>/dev/null)" = "bt-$kd-ro" ] && ok "ssh t1 is now bt-$kd-ro" || fail "ro login: $(hub runuser -u "bt-$kd" -- ssh t1 id -un 2>&1)"
hub runuser -u "bt-$kd" -- ssh t1 'ls /srv/t1-dev' >/dev/null 2>&1 && ok "read-only reads its folder" || fail "ro read /srv"
if hub runuser -u "bt-$kd" -- ssh t1 'touch /srv/t1-dev/y' 2>/dev/null; then fail "read-only wrote to its folder"; else ok "but does not write it"; fi
# What the spaces ran on t1 is recorded where only root reads it, and each
# space sees its own only.
rec=$(docker exec "$P-t1" cat /var/log/blackthorn/commands.log 2>&1)
echo "$rec" | grep -q " bt-$k1 from [^ ]*: touch /srv/t1-main/x" && ok "t1 recorded what t1-main ran, under its login" || fail "commands.log: $rec"
[ "$(docker exec "$P-t1" stat -c '%U %a' /var/log/blackthorn)" = "root 700" ] && ok "in a folder only root reads" || fail "log folder: $(docker exec "$P-t1" stat -c '%U %a' /var/log/blackthorn)"
if hub runuser -u "bt-$k1" -- ssh t1 'cat /var/log/blackthorn/commands.log' >/dev/null 2>&1; then fail "a space read t1's record"; else ok "which a space cannot read"; fi
docker exec "$P-t1" sh -c 'journalctl -t blackthorn --no-pager 2>/dev/null; cat /var/log/syslog /var/log/auth.log /var/log/messages 2>/dev/null' | grep -q "touch /srv/t1-main/x" && fail "the command is in t1's system log" || ok "nor is it in t1's system log"
mine=$(hub runuser -u "bt-$k1" -- ssh t1 'sudo -n /usr/local/libexec/blackthorn-record --mine' 2>&1)
echo "$mine" | grep -q "touch /srv/t1-main/x" && ok "t1-main lists its own commands there" || fail "--mine: $mine"
echo "$mine" | grep -q " bt-$kd" && fail "t1-main sees t1-dev's commands: $mine" || ok "and not another space's"
mine=$(hub runuser -u "bt-$kd" -- ssh t1 'sudo -n /usr/local/libexec/blackthorn-record --mine' 2>&1)
echo "$mine" | grep -q "sudo -n id -u" && ok "t1-dev lists what it ran as its user login, from its read-only one" || fail "--mine of t1-dev: $mine"
echo "$mine" | grep -q "touch /srv/t1-main/x" && fail "t1-dev sees t1-main's commands" || ok "and not t1-main's"
slog=$(docker exec "$P-t1" cat /var/log/blackthorn/sudo.log 2>&1)
echo "$slog" | grep -q "bt-$kd : .*COMMAND=.*id -u" && ok "what t1-dev ran with sudo is in sudo.log" || fail "sudo.log: $slog"
if printf 'from 1.1.1.1: forged\n' | hub runuser -u "bt-$k1" -- ssh t1 'SUDO_USER=bt-other sudo -n /usr/local/libexec/blackthorn-record' 2>/dev/null; then
  docker exec "$P-t1" grep -q " bt-other from 1.1.1.1: forged" /var/log/blackthorn/commands.log && fail "a space recorded a line under another name" || ok "a space records only under its own name"
else
  ok "a space records only under its own name"
fi
[ "$(hub systemctl is-active "blackthorn-space@$kd.service")" = active ] && ok "the space kept running through all that" || fail "t1-dev stopped"

thorn new t1 --name t1-ro --access read-only --root no >/dev/null
echo good-code | thorni login t1-ro >/dev/null
kr=$(key_of t1-ro)
hub grep -q "User bt-$kr-ro" "/var/lib/blackthorn/spaces/$kr/.ssh/config" && ok "t1-ro logs in read-only" || fail "ro ssh config"
hub grep -q "read-only" "/var/lib/blackthorn/spaces/$kr/t1-ro/CLAUDE.md" && ok "and its instructions say so" || fail "ro CLAUDE.md"
expect_reach 30 t1-ro t1 ok
c=$(certs_of "$kr")
echo "$c" | grep -q "space-$kr-ro" && ! echo "$c" | grep -q "space-$kr-main\|space-$kr-[0-9a-f]\{8\}" && ok "its certificate names only its read-only login" || fail "ro cert: $c"
if hub runuser -u "bt-$kr" -- ssh -l "bt-$kr" t1 true 2>/dev/null; then fail "a read-only space logged in as its user login"; else ok "it cannot log in as its user login"; fi
if hub runuser -u "bt-$kr" -- ssh t1 'touch /root/x' 2>/dev/null; then fail "the read-only space wrote as root"; else ok "it cannot write where root can"; fi

say "certificates: the recovery key, a new hub CA, certificates only"
hub sh -c "/usr/local/bin/thorn ca recovery | sed -n '/BEGIN OPENSSH PRIVATE KEY/,/END OPENSSH PRIVATE KEY/p' > /tmp/rk"
hub grep -q "BEGIN OPENSSH PRIVATE KEY" /tmp/rk && ok "thorn ca recovery prints the recovery key" || fail "recovery key: $(hub cat /tmp/rk)"
# Line 2 starts every unencrypted ed25519 key alike; line 4 is its own.
part=$(hub sed -n 4p /tmp/rk)
[ -z "$(hub grep -rlF "$part" /etc/blackthorn /var/lib/blackthorn 2>/dev/null)" ] && ok "and does not keep it" || fail "the recovery key is kept on the hub"
thorn ca recovery 2>&1 | grep -q -- "--replace" && ok "a second one needs --replace" || fail "recovery twice"
thorn _tick >/dev/null 2>&1
[ "$(docker exec "$P-t1" grep -c '^ssh-ed25519 ' /etc/ssh/blackthorn/ca.pub)" = 2 ] && ok "t1 learns to trust it too" || fail "t1 ca.pub: $(docker exec "$P-t1" cat /etc/ssh/blackthorn/ca.pub)"
old=$(docker exec "$P-t1" head -1 /etc/ssh/blackthorn/ca.pub)
thorn ca rotate --recovery-key /tmp/rk | grep -q "^t1: done" && ok "thorn ca rotate, signed by the recovery key" || fail "rotate: $(thorn ca rotate --recovery-key /tmp/rk 2>&1)"
[ "$(docker exec "$P-t1" head -1 /etc/ssh/blackthorn/ca.pub)" != "$old" ] && ok "t1 now trusts the new hub CA, not the old" || fail "t1 still has the old CA"
[ "$(hub runuser -u "bt-$k1" -- ssh -o ControlMaster=no -o ControlPath=none t1 id -un 2>/dev/null)" = "bt-$k1" ] && ok "the space logs in with a certificate of the new CA" || fail "login after rotate: $(hub runuser -u "bt-$k1" -- ssh -o ControlMaster=no -o ControlPath=none t1 id -un 2>&1)"
thorn host drop-key t1 | grep -q "only certificates" && ok "thorn host drop-key" || fail "drop-key: $(thorn host drop-key t1 2>&1)"
docker exec "$P-t1" grep -q blackthorn-ssh /root/.ssh/authorized_keys && fail "blackthorn's key line stayed" || ok "its key line is gone from t1"
thorn host check t1 >/dev/null 2>&1 && ok "and blackthorn still logs in, with a certificate" || fail "check after drop-key: $(thorn host check t1 2>&1)"
web_get /settings | grep -q 'id="ca"' && ok "Settings shows the certificates" || fail "ca card"
web_get /host/t1 | grep -q "Only certificates open it" && ok "and t1's page says only certificates open it" || fail "host page ca"

say "a machine whose clock is off"
# t1 answers the time 15 minutes ahead (its sshd keeps the real one).
docker exec "$P-t1" sh -c 'printf "#!/bin/sh\nif [ \"\$1\" = +%%s ]; then echo \$(( \$(/usr/bin/date +%%s) + 900 )); else exec /usr/bin/date \"\$@\"; fi\n" > /usr/local/bin/date; chmod 755 /usr/local/bin/date'
out=$(thorn host check t1 2>&1)
echo "$out" | grep -q "clock is 15 min ahead of the hub's" && ok "thorn host check finds t1's clock 15 min ahead" || fail "clock check: $out"
hub grep -qE '"t1":\{[^}]*"offset":(89[0-9]|90[0-9])' /var/lib/blackthorn/clock.json && ok "and records it" || fail "clock.json: $(hub cat /var/lib/blackthorn/clock.json 2>&1)"
thorn _tick >/dev/null 2>&1; thorn _certs >/dev/null 2>&1
hub grep "principals=[^ ]*space-$k1-" /var/log/blackthorn/certs.log | tail -1 | grep -qE "for-clocks=-0m\+1[56]m" && ok "the space's certificate reaches 15 min further" || fail "cert window: $(hub tail -3 /var/log/blackthorn/certs.log)"
[ "$(hub runuser -u "bt-$k1" -- ssh -o ControlMaster=no -o ControlPath=none t1 id -un 2>/dev/null)" = "bt-$k1" ] && ok "and still logs in" || fail "login with a wider certificate: $(hub runuser -u "bt-$k1" -- ssh -o ControlMaster=no -o ControlPath=none t1 id -un 2>&1)"
web_get /host/t1 | grep -q "Its clock is 15 min ahead" && ok "t1's page says its clock is off" || fail "host page clock"
web_get / | grep -q "clock is 15 min ahead" && ok "and so do the hub checks" || fail "health clock"
docker exec "$P-t1" rm -f /usr/local/bin/date
thorn host check t1 2>&1 | grep -q "clock is" && fail "the clock warning stayed" || ok "once it keeps time, the warning goes"
thorn _tick >/dev/null 2>&1; thorn _certs >/dev/null 2>&1
hub grep "principals=[^ ]*space-$k1-" /var/log/blackthorn/certs.log | tail -1 | grep -q "for-clocks" && fail "the certificate stayed wider" || ok "and its certificate is ten minutes again"

say "root on approval"
thorn new t1 --name t1-ask --root ask >/dev/null
ka=$(key_of t1-ask)
echo good-code | thorni login t1-ask >/dev/null
docker exec "$P-t1" grep -q "NOPASSWD: /usr/local/bin/blackthorn-ask" "/etc/sudoers.d/bt-$ka-root" && ok "its sudo is for blackthorn-ask alone" || fail "ask sudo rule: $(docker exec "$P-t1" cat "/etc/sudoers.d/bt-$ka-root" 2>&1)"
if hub runuser -u "bt-$ka" -- ssh t1 'sudo -n id -u' 2>/dev/null; then fail "plain sudo works"; else ok "plain sudo does not"; fi
hub grep -q "blackthorn-ask" "/var/lib/blackthorn/spaces/$ka/t1-ask/CLAUDE.md" && ok "its instructions say how to ask" || fail "ask CLAUDE.md"
ask_id() { local id=""; for _ in $(seq 40); do id=$(thorn approvals | awk -v w="$1" 'index($0, w) {print prev; exit} {prev=$1}'); [ -n "$id" ] && break; sleep 1; done; echo "$id"; }
docker exec -d "$P-hub" sh -c "runuser -u bt-$ka -- ssh t1 \"sudo -n blackthorn-ask 'id -u >/tmp/asked; echo hi-from-root'\" >/tmp/ask1.out 2>&1; echo \$? >/tmp/ask1.rc"
id1=$(ask_id "id -u >/tmp/asked")
[ -n "$id1" ] && ok "the hub sees the ask, with its command" || fail "no ask: $(thorn approvals)"
web_get /approvals | grep -q "$id1" && ok "on the Approvals page" || fail "approvals page"
web_get / | grep -q 'class="count">1<' && ok "the menu counts it" || fail "approvals count"
thorn approve "$id1" | grep -q "approved" && ok "thorn approve" || fail "approve"
for _ in $(seq 20); do hub test -s /tmp/ask1.rc && break; sleep 1; done
[ "$(hub cat /tmp/ask1.rc 2>/dev/null)" = 0 ] && hub grep -q hi-from-root /tmp/ask1.out && ok "it ran, and its output came back" || fail "ask 1: rc $(hub cat /tmp/ask1.rc 2>&1), $(hub cat /tmp/ask1.out 2>&1)"
[ "$(docker exec "$P-t1" cat /tmp/asked 2>/dev/null)" = 0 ] && ok "as root" || fail "not root"
docker exec -d "$P-hub" sh -c "runuser -u bt-$ka -- ssh t1 \"sudo -n blackthorn-ask 'touch /root/nope'\" >/tmp/ask2.out 2>&1; echo \$? >/tmp/ask2.rc"
id2=$(ask_id "touch /root/nope")
thorn deny "$id2" --reason "not now" | grep -q "refused" && ok "thorn deny" || fail "deny: $id2"
for _ in $(seq 20); do hub test -s /tmp/ask2.rc && break; sleep 1; done
[ "$(hub cat /tmp/ask2.rc 2>/dev/null)" = 77 ] && hub grep -q "not now" /tmp/ask2.out && ok "a refused ask exits 77, with the reason" || fail "ask 2: rc $(hub cat /tmp/ask2.rc 2>&1), $(hub cat /tmp/ask2.out 2>&1)"
docker exec "$P-t1" test -e /root/nope && fail "a refused command ran" || ok "and did not run"
docker exec -d "$P-hub" sh -c "printf 'echo from-a-script\n' | runuser -u bt-$ka -- ssh t1 \"sudo -n blackthorn-ask 'sh -s'\" >/tmp/ask3.out 2>&1; echo \$? >/tmp/ask3.rc"
id3=$(ask_id "sh -s")
thorn approvals | grep -q "| echo from-a-script" && ok "a script on standard input is shown with the ask" || fail "stdin not shown: $(thorn approvals)"
thorn approve "$id3" >/dev/null
for _ in $(seq 20); do hub test -s /tmp/ask3.rc && break; sleep 1; done
hub grep -q from-a-script /tmp/ask3.out && ok "and runs as it was shown" || fail "ask 3: $(hub cat /tmp/ask3.out 2>&1)"
thorn log t1-ask | grep -q "asked for root" && thorn log t1-ask | grep -q "refused root" && ok "the space's log has the asks and who decided" || fail "ask log: $(thorn log t1-ask)"
thorn rm t1-ask --purge >/dev/null

say "an agent's terminal tells how it stands"
thorn new t1 --name t1-sick >/dev/null
ks=$(key_of t1-sick)
echo good-code | thorni login t1-sick >/dev/null
sleep 2
thorn ls | grep "^t1-sick " | grep -q "running" && ok "a space that serves is running" || fail "t1-sick: $(thorn ls)"
# How its Claude starts next: "broken", "signed-out", "asks", or well.
sick() {
  hub runuser -u "bt-$ks" -- sh -c "cd && rm -f fake-claude.broken fake-claude.signed-out fake-claude.asks && { [ -z '$1' ] || touch 'fake-claude.$1'; }"
  thorn restart t1-sick >/dev/null
  sleep 3
}
sick broken
[ "$(hub systemctl is-active "blackthorn-space@$ks")" = active ] && ok "an agent that keeps ending leaves its unit active" || fail "unit of t1-sick"
thorn ls | grep "^t1-sick " | grep -q "failed" && ok "and is failed all the same" || fail "broken: $(thorn ls)"
thorn status | grep "t1-sick" | grep -q "failed.*thorn attach t1-sick" && ok "thorn status says where to look" || fail "broken status: $(thorn status)"
# thorn doctor: the same, as a list of what to fix (and status 1), and a
# report for someone who helps.
d=$(thorn doctor 2>&1) && fail "doctor finds nothing wrong with a failed space: $d"
echo "$d" | grep -q "the firewall is loaded" && echo "$d" | grep -A1 "FAIL  claude of space t1-sick failed" | grep -q -- "-> sudo thorn attach t1-sick --agent claude shows why" && ok "thorn doctor names what is wrong and what to do" || fail "doctor: $d"
echo "$d" | grep -q "is \(inactive\|failed\|unknown\)$" && fail "doctor: a unit of the hub does not run: $d" || ok "and finds the hub's own services running"
d=$(thorn doctor --report 2>&1 || true)
echo "$d" | grep -q "^unit blackthorn-api.service: active" && echo "$d" | grep -q "^space t1-sick: claude failed" && echo "$d" | grep -q "the hub's log, its last lines:" && ok "thorn doctor --report adds the units, the spaces and the log" || fail "doctor report: $d"
thorn agent ls t1-sick | grep -q "^claude .*failed" && ok "thorn agent ls agrees" || fail "broken agent ls: $(thorn agent ls t1-sick)"
sleep 6
thorn ls | grep "^t1-sick " | grep -q "failed" && ok "also between two tries" || fail "broken, later: $(thorn ls)"
sick signed-out
thorn ls | grep "^t1-sick " | grep -q "needs login" && ok "a Claude that says it is signed out needs login" || fail "signed out: $(thorn ls)"
sick asks
thorn ls | grep "^t1-sick " | grep -q "waiting for you" && ok "one that asks before it serves is waiting" || fail "asks: $(thorn ls)"
thorn _tick 2>&1 | grep -q "t1-sick: answering" && ok "the tick answers Claude Code's Remote Control question" || fail "no answer from the tick"
sleep 1
[ "$(hub cat "/var/lib/blackthorn/spaces/$ks/fake-claude.answer" 2>&1)" = y ] && ok "with yes" || fail "answer: $(hub cat "/var/lib/blackthorn/spaces/$ks/fake-claude.answer" 2>&1)"
thorn ls | grep "^t1-sick " | grep -q "running" && ok "and the space is running again" || fail "after the answer: $(thorn ls)"
thorn rm t1-sick --purge >/dev/null

# The web: going up takes a code, going down does not.
web_post /login --data-urlencode "user=frakw" --data-urlencode "password=$PASSWORD" --data-urlencode "code=$(fresh_code $WEB_SECRET)" >/dev/null
C=$(csrf)
r=$(web_post /space/t1-dev/access --data-urlencode "csrf=$C" --data-urlencode "access=user")
case "$r" in *"fresh%20code"*) ok "going up to user needs a code";; *) fail "access up without a code: $r";; esac
r=$(web_post /space/t1-dev/root --data-urlencode "csrf=$C" --data-urlencode "root_for=1h")
case "$r" in *"fresh%20code"*) ok "root needs a code";; *) fail "root without a code: $r";; esac
thorn root t1-dev --for 1m | grep -q "has root on t1 until" && ok "thorn root --for" || fail "root for"
out=$(thorn root t1-ro --for 1h 2>&1) && fail "two spaces with root on t1: $out" || ok "one space at a time has root on a machine"
echo "$out" | grep -q "t1-dev has root on t1" && ok "it says who has it" || fail "root holder: $out"
[ "$(hub runuser -u "bt-$kd" -- ssh t1 id -un 2>/dev/null)" = "bt-$kd" ] && ok "root goes through its user login" || fail "root login"
web_get /space/t1-dev | grep -q "Take root back</button>" && ok "the space page offers to take root back" || fail "no revoke button"
web_get /host/t1 | grep -q "logins of its own" && ok "the machine page lists the spaces' logins" || fail "host page logins"
web_get /map.svg | grep -q 'class="wire ro"' && ok "the map draws read-only logins" || fail "map ro wire"
web_get /map.svg | grep -q 'class="wire admin"' && ok "and root" || fail "map root wire"

say "what a space did: its commands, recorded by root"
d="/var/lib/blackthorn/spaces/$kr/.claude/projects/-var-lib-blackthorn-spaces-$kr-t1-ro"
cid=6c3d2e1f-1111-4222-8333-444455556666
hubi runuser -u "bt-$kr" -- sh -c "mkdir -p '$d' && cat > '$d/$cid.jsonl'" <<'JSONL'
{"type":"user","message":{"role":"user","content":"how full is the disk?"}}
{"type":"assistant","timestamp":"2026-11-20T08:00:05.120Z","message":{"content":[{"type":"tool_use","id":"x1","name":"Bash","input":{"command":"ssh t1 'df -h /'"}}]}}
JSONL
thorn _tick >/dev/null 2>&1
thorn log t1-ro | grep -q "ssh t1 'df -h /'" && ok "thorn log lists the command" || fail "thorn log: $(thorn log t1-ro)"
[ "$(hub stat -c %U "/var/log/blackthorn/$kr.log")" = root ] && ok "kept in a root-owned log" || fail "log owner"
web_get /space/t1-ro | grep -q "df -h /" && ok "the space page shows it under Activity" || fail "activity card"
hubi runuser -u "bt-$kr" -- sh -c "echo '{}' > '$d/$cid.jsonl'"
thorn _tick >/dev/null 2>&1
thorn log t1-ro | grep -q "NOTE: transcript got shorter" && ok "a transcript that shrinks is noted" || fail "shrink note"
thorn log t1-ro | grep -q "df -h" && ok "and what it held stays in the log" || fail "log kept"
hub test -s /var/lib/blackthorn/reach.json && ok "the tick checks the machines" || fail "no reach.json"
web_get /spaces | grep -q 'class="reach-link ok"' && ok "a space card shows it reaches its machine" || fail "link icon: $(hub cat /var/lib/blackthorn/reach.json)"

say "the new space form"
page=$(web_get /spaces)
echo "$page" | grep -q 'name="name" required pattern=' && ok "a new space's name is asked for" || fail "name field: $(echo "$page" | grep -o '<input name="name"[^>]*>')"
echo "$page" | grep -q 'data-taken="[^"]*t1-ro' && ok "with the names already taken" || fail "taken names"
echo "$page" | grep -q 'value="t1" data-tiers="read-only user root" data-ask="1"' && ok "each machine says what it offers" || fail "machine offers: $(echo "$page" | grep -o '<option value="t1"[^>]*>')"
echo "$page" | grep -q 'name="agent-claude" checked' && ! echo "$page" | grep -q 'name="agent-codex"' && ok "an agent whose program is not installed is not offered" || fail "agents offered: $(echo "$page" | grep -o 'name="agent-[a-z]*"[^>]*>' | tr '\n' ' ')"
C=$(csrf)
r=$(web_post /spaces --data-urlencode "csrf=$C" --data-urlencode "name=t1-nocode" --data-urlencode "host=t1" --data-urlencode "agent-claude=on" --data-urlencode "login=user")
case "$r" in *"err="*) ok "a space is not created without a fresh code";; *) fail "space without a code: $r";; esac
thorn ls | grep -q t1-nocode && fail "the space without a code exists" || ok "and none appeared"
r=$(web_post /spaces --data-urlencode "csrf=$C" --data-urlencode "host=t1" --data-urlencode "agent-claude=on" --data-urlencode "login=user" --data-urlencode "code=$(fresh_code $WEB_SECRET)")
case "$r" in *"err=give%20the%20space%20a%20name"*) ok "a space without a name is refused";; *) fail "no name: $r";; esac
r=$(web_post /spaces --data-urlencode "csrf=$C" --data-urlencode "name=t1-ro" --data-urlencode "host=t1" --data-urlencode "agent-claude=on" --data-urlencode "login=user" --data-urlencode "code=$(fresh_code $WEB_SECRET)")
case "$r" in *"err=there%20is%20already%20a%20space%20named"*) ok "and one with a name taken";; *) fail "taken name: $r";; esac
r=$(web_post /spaces --data-urlencode "csrf=$C" --data-urlencode "name=Bad_Name" --data-urlencode "host=t1" --data-urlencode "agent-claude=on" --data-urlencode "login=user" --data-urlencode "code=$(fresh_code $WEB_SECRET)")
case "$r" in *"err=space%20name"*"not%20allowed"*) ok "and one the address cannot take";; *) fail "bad name: $r";; esac

say "what a space's user may read on the hub"
ka=$(key_of t1-ro); kb=$(key_of t1-claude)
thorn _tick >/dev/null 2>&1 || true
hub runuser -u "bt-$ka" -- cat "/var/lib/blackthorn/launch/$ka.toml" >/dev/null 2>&1 && ok "its own launch file" || fail "own launch file: $(hub ls -l /var/lib/blackthorn/launch/)"
hub runuser -u "bt-$ka" -- cat "/var/lib/blackthorn/launch/$kb.toml" >/dev/null 2>&1 && fail "it reads another space's launch file" || ok "not another space's"
for f in reach.json clock.json; do
  hub test -e "/var/lib/blackthorn/$f" || continue
  hub runuser -u "bt-$ka" -- cat "/var/lib/blackthorn/$f" >/dev/null 2>&1 && fail "it reads $f" || ok "nor $f, which names every machine"
done

say "secrets"
sv=re_test_SECRET_value_12345
out=$(printf '%s\n' "$sv" | thorni secret set t1-ro resend --url https://resend.com/api-keys --note "sending only" --remind-days 90 2>&1)
echo "$out" | grep -q "^t1: done" && ok "thorn secret set puts it on t1" || fail "secret set: $out"
f="/etc/blackthorn/secrets/$kr/resend"
[ "$(docker exec "$P-t1" stat -c '%U:%G %a' "$f" 2>&1)" = "root:bt-$kr 640" ] && ok "as root's file, read by the space's logins alone" || fail "secret file: $(docker exec "$P-t1" stat -c '%U:%G %a' "$f" 2>&1)"
[ "$(docker exec "$P-t1" cat "$f")" = "$sv" ] && ok "with the value" || fail "secret value on t1"
[ "$(hub runuser -u "bt-$kr" -- ssh -o ControlMaster=no -o ControlPath=none t1 cat "$f" 2>/dev/null)" = "$sv" ] && ok "the space's own login reads it" || fail "space reads secret: $(hub runuser -u "bt-$kr" -- ssh -o ControlMaster=no -o ControlPath=none t1 cat "$f" 2>&1)"
docker exec "$P-t1" runuser -u "bt-$kd" -- cat "$f" >/dev/null 2>&1 && fail "another space's login read it" || ok "another space's login does not"
hub grep -rqF "$sv" /var/lib/blackthorn /etc/blackthorn && fail "the value is on the hub in the clear" || ok "the hub keeps it sealed"
hub grep -q "/etc/blackthorn/secrets/$kr/resend" "/var/lib/blackthorn/spaces/$kr/t1-ro/CLAUDE.md" && ok "the space's instructions say where it is" || fail "CLAUDE.md secret"
hub grep -qF "$sv" "/var/lib/blackthorn/spaces/$kr/t1-ro/CLAUDE.md" && fail "the instructions hold the value" || ok "but not what it is"
thorn secret ls t1-ro | grep -q "t1-ro resend" && ok "thorn secret ls" || fail "secret ls: $(thorn secret ls t1-ro)"
web_get /space/t1-ro | grep -q 'id="secrets"' && ok "the space page lists its secrets" || fail "secrets card"
web_get /settings | grep -q "resend" && ok "and Settings lists every secret" || fail "all secrets card"
printf '%s\n' "${sv}2" | thorni secret set t1-ro resend >/dev/null 2>&1
[ "$(docker exec "$P-t1" cat "$f")" = "${sv}2" ] && ok "setting it again replaces it" || fail "secret replaced"
if docker exec "$P-t1" test -d /run/systemd/system; then
  out=$(printf 'x\n' | thorni secret set t1-ro other --restart ssh.service 2>&1)
  echo "$out" | grep -q "^t1: done (secret other put there; ssh.service not restarted" && ok "a unit the space may not restart is not, and it says so" || fail "restart refusal: $out"
  thorn secret rm t1-ro other >/dev/null 2>&1
fi
hubi runuser -u "bt-$kr" -- sh -c "cat >> '$d/$cid.jsonl'" <<JSONL
{"type":"assistant","timestamp":"2026-11-20T08:01:05.120Z","message":{"content":[{"type":"tool_use","id":"x2","name":"Bash","input":{"command":"ssh t1 'echo ${sv}2'"}}]}}
JSONL
thorn _tick >/dev/null 2>&1
thorn secret ls t1-ro | grep -q "SEEN in chat" && ok "a secret printed in a chat is noticed" || fail "leak: $(thorn secret ls t1-ro)"
page=$(web_get /space/t1-ro)
echo "$page" | grep -qF "${sv}2" && fail "the web page shows the value" || ok "and masked on the web"
echo "$page" | grep -q "\[secret: resend\]" && ok "as [secret: resend]" || fail "mask: $(echo "$page" | grep -o 'echo.\{0,60\}' | head -3)"
echo "$page" | grep -q "seen in a chat" && ok "the space page says to replace it" || fail "leak badge"
thorn log t1-ro | grep -q "the secret resend appeared" && ok "the space's log says so" || fail "leak log"
thorn secret rm t1-ro resend | grep -q "^t1: done" && ok "thorn secret rm" || fail "secret rm"
docker exec "$P-t1" test -e "$f" && fail "the secret stayed on t1" || ok "and it is gone from t1"

say "a new chat with a name"
thorn chat new t2-claude --name "disk check" >/dev/null
sleep 3
hub tail -1 "/var/lib/blackthorn/spaces/$k2/fake-claude.args" | grep -Eq -- "--name [0-9a-f]{8} disk check" && ok "the new chat starts with the id's start and its name" || fail "chat name: $(hub tail -1 "/var/lib/blackthorn/spaces/$k2/fake-claude.args")"
web_get /chats | grep -q 'href="/space/t2-claude/claude/chat/' && ok "the Chats page lists chats, with their space" || fail "chats page: $(web_get /chats | head -c 600)"
web_get /chats | grep -q 'action="/chats"' && ok "and starts new ones" || fail "no new chat form"
r=$(admin curl -s -o /dev/null -w '%{redirect_url}' -b /tmp/jar "http://$HUB:7180/bridges")
case "$r" in *"/spaces") ok "the old bridges page goes to Spaces";; *) fail "bridges redirect: $r";; esac

echo "   waiting for t1-dev's root to run out (tick runs every minute)..."
for _ in $(seq 75); do docker exec "$P-t1" test -e "/etc/sudoers.d/bt-$kd-root" || break; sleep 2; done
docker exec "$P-t1" test -e "/etc/sudoers.d/bt-$kd-root" && fail "root did not end" || ok "root ended by itself when its time was up"
[ "$(hub runuser -u "bt-$kd" -- ssh t1 id -un 2>/dev/null)" = "bt-$kd-ro" ] && ok "back to its usual login" || fail "after root: $(hub runuser -u "bt-$kd" -- ssh t1 id -un 2>&1)"
[ "$(hub systemctl is-active "blackthorn-space@$kd.service")" = active ] && ok "still running" || fail "t1-dev stopped when root ended"
thorn rm t1-dev --purge --purge-data >/dev/null
docker exec "$P-t1" id "bt-$kd" >/dev/null 2>&1 && fail "bt-$kd is still on t1" || ok "its logins on t1 went with it"
docker exec "$P-t1" test -e /srv/t1-dev && fail "/srv/t1-dev stayed" || ok "and its folder, as asked"

say "codex spaces"
hub mv /usr/local/bin/claude /usr/local/bin/claude.off
out=$(thorn new t1 --name t1-noclaude 2>&1) && fail "a Claude space before Claude Code is installed: $out" || ok "no Claude space before Claude Code is installed"
echo "$out" | grep -q "thorn agent install claude" && ok "and it says how to install it" || fail "claude hint: $out"
hub mv /usr/local/bin/claude.off /usr/local/bin/claude
web_get /settings | grep -q 'action="/claude/install"' && ok "Settings offers to update Claude Code" || fail "claude card"
out=$(thorn new t1 --agent codex 2>&1) && fail "a Codex space before Codex is installed: $out" || ok "no Codex space before Codex is installed"
echo "$out" | grep -q "thorn agent install codex" && ok "and it says how to install it" || fail "codex hint: $out"
docker cp "$HERE/fake-codex" "$P-hub:/usr/local/bin/codex"
hub chmod 755 /usr/local/bin/codex
thorn agent status | grep -q "^Codex: installed: codex-cli 0.0.0" && ok "thorn agent status lists every program" || fail "agent status: $(thorn agent status 2>&1)"
thorn agent status aider 2>&1 | grep -q "put in place by hand" && ok "and says which it does not install" || fail "agent status aider: $(thorn agent status aider 2>&1)"
thorn codex status | grep -q "installed: codex-cli 0.0.0" && ok "thorn codex status (the old spelling) shows its version" || fail "codex status: $(thorn codex status)"
web_get /settings | grep -q 'action="/codex/install"' && ok "Settings offers to update Codex" || fail "codex card"
page=$(web_get /spaces)
echo "$page" | grep -q 'name="agent-codex"' && echo "$page" | grep -q 'details class="more" data-agent="codex" hidden' && ok "once installed the new space form offers Codex, its options shown only while it is ticked" || fail "agent options: $(echo "$page" | grep -o 'name="agent-[a-z]*"[^>]*>' | tr '\n' ' ')"
thorn new t1 --agent codex --root no | grep -q "created space t1-codex" && ok "thorn new t1 --agent codex creates t1-codex" || fail "codex space"
kc=$(key_of t1-codex)
hub grep -q 'trust_level = "trusted"' "/var/lib/blackthorn/spaces/$kc/.codex/config.toml" && ok "its Codex config trusts its work folder" || fail "codex config"
hub test -f "/var/lib/blackthorn/spaces/$kc/t1-codex/AGENTS.md" && ok "its instructions are in AGENTS.md" || fail "AGENTS.md"
web_get /space/t1-codex | grep -q "Sign in to Codex" && ok "the space page offers the Codex sign-in" || fail "codex sign-in card"
C=$(csrf)
page=$(admin curl -s -b /tmp/jar -c /tmp/jar --data-urlencode "csrf=$C" "http://$HUB:7180/space/t1-codex/login")
echo "$page" | grep -q 'FAKE-0042' && ok "web sign-in shows the device code" || fail "device code page: $(echo "$page" | head -c 800)"
echo "$page" | grep -q 'https://auth.openai.example/codex/device' && ok "and the page to enter it on" || fail "device page link"
r=$(web_post /space/t1-codex/login-finish --data-urlencode "csrf=$C")
case "$r" in *"ok=signed"*) ok "it finishes once the code is entered";; *) fail "codex sign-in: $r";; esac
for _ in $(seq 30); do thorn codex chats t1-codex >/dev/null 2>&1 && break; sleep 1; done
thorn codex chats t1-codex | grep -q "no chats in t1-codex yet" && ok "the space runs Codex behind the bridge" || fail "codex bridge: $(thorn codex chats t1-codex 2>&1); $(thorn screen t1-codex 2>&1 | tail -5)"

say "codex chats"
out=$(thorn codex new t1-codex "hello codex")
cid=$(echo "$out" | awk '/started chat/{print $3}')
[ -n "$cid" ] && ok "thorn codex new starts a chat" || fail "codex new: $out"
hub grep -q "thread/start approvalPolicy=on-request sandbox=danger-full-access" "/var/lib/blackthorn/spaces/$kc/fake-codex.args" && ok "Codex runs without its own sandbox, asking first" || fail "codex args: $(hub cat "/var/lib/blackthorn/spaces/$kc/fake-codex.args" 2>&1)"
for _ in $(seq 10); do thorn codex show t1-codex "$cid" | grep -q "You said" && break; sleep 1; done
thorn codex show t1-codex "${cid%%-*}" | grep -q "You said: \*\*hello codex\*\*" && ok "and shows Codex's answer (by the start of its id too)" || fail "codex show: $(thorn codex show t1-codex "$cid" 2>&1)"
thorn codex show t1-codex "$cid" | grep -q "sent by hub:" && ok "with who sent the message" || fail "codex sender: $(thorn codex show t1-codex "$cid" 2>&1)"
# The same under `thorn chat`, whichever agent's.
[ -n "$(thorn chat ls t1-codex)" ] && [ "$(thorn chat ls t1-codex | awk '{print $1}')" = "$(thorn codex chats t1-codex | awk '{print $1}')" ] && ok "thorn chat ls lists a Codex space's chats" || fail "chat ls for codex: $(thorn chat ls t1-codex 2>&1)"
thorn chat show t1-codex "${cid%%-*}" --agent codex | grep -q "You said: \*\*hello codex\*\*" && ok "thorn chat show prints one, with --agent too" || fail "chat show for codex: $(thorn chat show t1-codex "$cid" --agent codex 2>&1)"
thorn chat ls t1-codex --agent claude 2>&1 | grep -q "runs no claude; it runs codex" && ok "an agent the space does not run is said so" || fail "chat --agent claude: $(thorn chat ls t1-codex --agent claude 2>&1)"
thorn chat new t1-codex 2>&1 | grep -q "starts with a message" && ok "a chat of a bridged agent needs its first message" || fail "chat new without a message: $(thorn chat new t1-codex 2>&1)"
thorn chat open t1-codex "$cid" 2>&1 | grep -q "open is for Claude's chats" && ok "what only Claude's chats have says so" || fail "chat open for codex: $(thorn chat open t1-codex "$cid" 2>&1)"
thorn chat rename t1-main 00000000 x 2>&1 | grep -q "not renamed from the command line" && ok "and what Claude's chats do not have here" || fail "chat rename for claude: $(thorn chat rename t1-main 00000000 x 2>&1)"
thorn chat --help | grep -q "answer" && ! thorn codex --help | grep -q "^  chats " && ok "thorn chat lists every verb; thorn codex keeps the old ones out of sight" || fail "help: $(thorn codex --help)"
md=$(thorn codex export t1-codex "${cid%%-*}" 2>&1)
echo "$md" | grep -q "^## Codex" && echo "$md" | grep -q "You said: \*\*hello codex\*\*" && ok "thorn codex export writes the chat as Markdown" || fail "codex export: $md"
admin curl -s -b /tmp/jar "http://$HUB:7180/space/t1-codex/codex/chat/$cid/export?format=openai" | grep -q '"role": "assistant"' && ok "and the web as chat messages" || fail "codex web export: $(admin curl -s -b /tmp/jar "http://$HUB:7180/space/t1-codex/codex/chat/$cid/export?format=openai" | head -c 500)"
web_get /space/t1-codex | grep -q "/space/t1-codex/codex/chat/$cid" && ok "the space page lists the chat" || fail "codex chats card: $(web_get /space/t1-codex | grep -o 'id="chats".\{0,800\}')"
web_get "/space/t1-codex/codex/chat/$cid" | grep -q "<strong>hello codex</strong>" && ok "the chat page shows Codex's answer as Markdown" || fail "codex page: $(web_get "/space/t1-codex/codex/chat/$cid" | head -c 1500)"
web_get "/space/t1-codex/codex/chat/$cid/feed?turns=30&since=0" | grep -q '"version"' && ok "and its feed" || fail "codex feed: $(web_get "/space/t1-codex/codex/chat/$cid/feed?turns=30&since=0")"
C=$(csrf)
r=$(web_post /space/t1-codex/codex-unlock --data-urlencode "csrf=$C" --data-urlencode "password=$PASSWORD" --data-urlencode "code=$(fresh_code $WEB_SECRET)")
case "$r" in *"ok=unlocked"*) ok "the space page unlocks this browser for Codex";; *) fail "codex unlock: $r";; esac
r=$(web_post /space/t1-codex/codex-new --data-urlencode "csrf=$C" --data-urlencode "text=run uptime on t1")
cid2=${r##*/chat/}
case "$r" in */space/t1-codex/codex/chat/*) ok "a chat started on the web opens its page";; *) fail "codex web new: $r";; esac
for _ in $(seq 10); do web_get "/space/t1-codex/codex/chat/$cid2" | grep -q "Codex asks to run" && break; sleep 1; done
page=$(web_get "/space/t1-codex/codex/chat/$cid2")
echo "$page" | grep -q "Codex asks to run" && echo "$page" | grep -q "ssh t1 uptime" && ok "what Codex asks to run shows" || fail "codex ask: $(echo "$page" | grep -o 'id="chat-state".\{0,1500\}')"
echo "$page" | grep -q "Allow once" && ok "with buttons to answer" || fail "codex ask buttons"
# A chat that waits for an answer is said to the ntfy topic, once.
thorn notify set "http://$ADMIN:8099/bt-e2e-topic" >/dev/null
thorn _tick >/dev/null 2>&1 || true
got=""
for _ in $(seq 20); do admin grep -q "t1-codex: a chat of Codex waits for your answer" /tmp/ntfy.req && { got=1; break; }; sleep 0.5; done
[ -n "$got" ] && ok "a chat waiting for an answer is notified" || fail "chat notice: $(admin tail -c 1500 /tmp/ntfy.req)"
thorn _tick >/dev/null 2>&1 || true
sleep 1
[ "$(admin grep -c "t1-codex: a chat of Codex waits for your answer" /tmp/ntfy.req)" = 1 ] && ok "and only once" || fail "chat notice repeated: $(admin grep -c "waits for your answer" /tmp/ntfy.req)"
thorn notify off >/dev/null
thorn codex chats t1-codex | grep -q "(waiting for you)" && ok "the list says it waits" || fail "codex waiting: $(thorn codex chats t1-codex)"
ask=$(echo "$page" | grep -o 'name="ask" value="[0-9]*"' | head -1 | cut -d'"' -f4)
r=$(web_post "/space/t1-codex/codex/chat/$cid2/answer" --data-urlencode "csrf=$C" --data-urlencode "ask=$ask" --data-urlencode "decision=accept")
case "$r" in *"ok=answered"*) ok "allowing it on the web";; *) fail "codex answer: $r";; esac
for _ in $(seq 10); do thorn codex show t1-codex "$cid2" | grep -q "t1 is up" && break; sleep 1; done
thorn codex show t1-codex "$cid2" | grep -q "\$ ssh t1 uptime (exit 0)" && ok "runs it" || fail "codex ran: $(thorn codex show t1-codex "$cid2" 2>&1)"
thorn log t1-codex | grep -q "Codex asked: allowed once" && ok "and the answer is in the space's log" || fail "codex answer log: $(thorn log t1-codex 2>&1 | tail -5)"

say "codex files and models"
web_json() { local path=$1; shift; admin curl -s -b /tmp/jar -c /tmp/jar --data-urlencode "csrf=$C" --data-urlencode "js=1" "$@" "http://$HUB:7180$path"; }
models=$(thorn codex models t1-codex)
echo "$models" | grep -q "^gpt-fake (default)" && echo "$models" | grep -q "^gpt-fake-mini .*(no pictures)" && ok "thorn codex models lists what Codex offers" || fail "codex models: $models"
echo "$models" | grep -q "gpt-hidden" && fail "a hidden model is listed" || ok "but not its hidden models"
page=$(web_get "/space/t1-codex/codex/chat/$cid2")
echo "$page" | grep -q 'data-efforts="minimal|low"' && ok "the chat page offers the models and their efforts" || fail "codex model picker: $(echo "$page" | grep -o 'class="codex-model".\{0,600\}')"
echo "$page" | grep -q 'id="chat-file"' && ok "and adding files" || fail "codex file input"
# A 1x1 PNG.
png=iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==
r=$(web_json "/space/t1-codex/codex/chat/$cid2/upload" --data-urlencode "filename=dot.png" --data-urlencode "data=$png")
up=$(echo "$r" | grep -o '"data":"[^"]*"' | cut -d'"' -f4)
case "$up" in .uploads/*-dot.png) ok "a picture is saved in the space";; *) fail "codex upload: $r";; esac
hub test -f "/var/lib/blackthorn/spaces/$kc/t1-codex/$up" && [ "$(hub stat -c %U "/var/lib/blackthorn/spaces/$kc/t1-codex/$up")" = "$(hub stat -c %U "/var/lib/blackthorn/spaces/$kc/t1-codex")" ] && ok "as the space's user, in its folder" || fail "codex upload owner"
# A bigger file than an ordinary form may carry (64 KB).
admin sh -c 'head -c 300000 /dev/urandom | base64 -w0 > /tmp/big.b64'
r=$(web_json "/space/t1-codex/codex/chat/$cid2/upload" --data-urlencode "filename=big.bin" --data-urlencode "data@/tmp/big.b64")
big=$(echo "$r" | grep -o '"data":"[^"]*"' | cut -d'"' -f4)
[ -n "$big" ] && [ "$(hub stat -c %s "/var/lib/blackthorn/spaces/$kc/t1-codex/$big")" = 300000 ] && ok "a 300 KB file is saved whole" || fail "codex big upload: $r"
r=$(thorn _tick 2>&1); echo "$r" | grep -q "codex: restarted" && fail "a current bridge is restarted: $r" || ok "a bridge on this thorn is left running"
r=$(web_json "/space/t1-codex/codex/chat/$cid2/send" --data-urlencode "text=look at this" --data-urlencode "files=$up" --data-urlencode "model=gpt-fake-mini" --data-urlencode "effort=low")
echo "$r" | grep -q '"ok":"sent"' && ok "a message goes with the picture and another model" || fail "codex send with: $r"
for _ in $(seq 10); do hub grep -q "turn/start model=gpt-fake-mini effort=low" "/var/lib/blackthorn/spaces/$kc/fake-codex.args" && break; sleep 1; done
hub grep -q "turn/start model=gpt-fake-mini effort=low" "/var/lib/blackthorn/spaces/$kc/fake-codex.args" && ok "Codex gets the model and effort" || fail "codex model: $(hub cat "/var/lib/blackthorn/spaces/$kc/fake-codex.args")"
hub grep -q "image /var/lib/blackthorn/spaces/$kc/t1-codex/$up exists=True" "/var/lib/blackthorn/spaces/$kc/fake-codex.args" && ok "and the picture, to show the model" || fail "codex image: $(hub cat "/var/lib/blackthorn/spaces/$kc/fake-codex.args")"
r=$(web_json "/space/t1-codex/codex/chat/$cid2/send" --data-urlencode "text=x" --data-urlencode "files=../../etc/passwd")
echo "$r" | grep -q '"error"' && ok "a path out of .uploads is refused" || fail "codex bad file: $r"
hub sh -c 'echo "some notes" > /tmp/notes.txt'
thorn codex send t1-codex "$cid2" "read the notes" --file /tmp/notes.txt | grep -q "^added .uploads/.*-notes.txt" && ok "thorn codex send --file adds a file" || fail "codex send --file"
for _ in $(seq 10); do thorn codex show t1-codex "$cid2" | grep -q "notes.txt" && break; sleep 1; done
show=$(thorn codex show t1-codex "$cid2")
echo "$show" | grep -q "files: dot.png" && echo "$show" | grep -q "files: notes.txt" && ok "the chat shows the files sent" || fail "codex files shown: $show"
web_get "/space/t1-codex/codex/chat/$cid2" | grep -q "<img src=\"/space/t1-codex/picture/codex/${up#.uploads/}\" alt=\"dot.png\">" && ok "and its page shows the picture" || fail "codex files on page"
[ "$(admin sh -c "curl -s -b /tmp/jar http://$HUB:7180/space/t1-codex/picture/codex/${up#.uploads/} | base64 -w0")" = "$png" ] && ok "as it was sent" || fail "codex picture"
admin curl -si -b /tmp/jar "http://$HUB:7180/space/t1-codex/picture/codex/${up#.uploads/}" | grep -qi '^content-type: image/png' && ok "as a picture" || fail "codex picture type"
hub sh -c "ln -s /etc/shadow /var/lib/blackthorn/spaces/$kc/t1-codex/.uploads/20260101-000000-l.png"
admin curl -si -b /tmp/jar "http://$HUB:7180/space/t1-codex/picture/codex/20260101-000000-l.png" | head -1 | grep -q 404 && ok "a link the space put there leads nowhere" || fail "codex picture link"
admin curl -si "http://$HUB:7180/space/t1-codex/picture/codex/${up#.uploads/}" | grep -qi '^location: /login' && ok "nor does it show without a login" || fail "picture without login"
hub tail -1 "/var/lib/blackthorn/spaces/$kc/fake-codex.args" | grep -q "turn/start model=gpt-fake-mini effort=low" && ok "the chat keeps its model" || fail "codex model kept: $(hub tail -3 "/var/lib/blackthorn/spaces/$kc/fake-codex.args")"
web_get "/space/t1-codex/codex/chat/$cid2" | grep -q '<option value="gpt-fake-mini" data-efforts="minimal|low" data-effort="low" selected>' && ok "and its page shows the model it uses" || fail "codex model shown: $(web_get "/space/t1-codex/codex/chat/$cid2" | grep -o 'class="codex-model".\{0,600\}')"
thorn codex send t1-codex "$cid" "slow work please" >/dev/null
for _ in $(seq 10); do thorn codex chats t1-codex | grep -q "(working)" && break; sleep 1; done
thorn codex chats t1-codex | grep "${cid}" | grep -q "(working)" && ok "a chat at work says so" || fail "codex working: $(thorn codex chats t1-codex)"
web_get "/space/t1-codex/codex/chat/$cid" | grep -q "Codex is working" && ok "and its page offers Stop" || fail "codex working page"
thorn codex stop t1-codex "$cid" >/dev/null && ok "thorn codex stop stops it" || fail "codex stop"
for _ in $(seq 10); do thorn codex show t1-codex "$cid" | grep -q "\[note\] stopped" && break; sleep 1; done
thorn codex show t1-codex "$cid" | grep -q "\[note\] stopped" && ok "and the chat says it stopped" || fail "codex stopped: $(thorn codex show t1-codex "$cid" 2>&1)"
thorn codex rename t1-codex "$cid" "Greeting" >/dev/null
thorn codex chats t1-codex | grep "$cid" | grep -q "Greeting" && ok "chats can be renamed" || fail "codex rename: $(thorn codex chats t1-codex)"
out=$(thorn codex new t1-codex "say hello" --name "named at start" 2>&1)
nc=$(echo "$out" | sed -n 's/^started chat //p')
thorn codex chats t1-codex | grep "$nc" | grep -q "named at start" && ok "a Codex chat can be named as it starts" || fail "codex new --name: $out / $(thorn codex chats t1-codex)"
web_get /chats | grep -o 'New Codex chat</summary>.\{0,700\}' | grep -q 'name="title"' && ok "and the Chats page asks Codex chats for a name too" || fail "chats page codex name field"
web_get /chats | grep -q "/space/t1-codex/codex/chat/$cid2" && ok "the Chats page lists Codex chats" || fail "codex on chats page"
thorn codex archive t1-codex "$cid" >/dev/null
thorn codex chats t1-codex | grep -q "$cid" && fail "an archived chat is still listed" || ok "an archived chat leaves the list"
thorn codex chats t1-codex --archived | grep -q "$cid" && ok "and is listed among the archived" || fail "codex chats --archived: $(thorn codex chats t1-codex --archived 2>&1)"
web_get /space/t1-codex | grep -q 'name="archived"' && ok "the space's page offers to show archived chats" || fail "archived box"
web_get /space/t1-codex | grep -q "codex/chat/$cid/unarchive" && fail "archived chats show unasked" || ok "which stay out of sight until asked for"
web_get '/space/t1-codex?archived=1' | grep -q "codex/chat/$cid/unarchive" && ok "and lists them, each with a way back" || fail "archived list on the page"
thorn codex unarchive t1-codex "${cid:0:8}" | grep -q "^brought back chat" && ok "thorn codex unarchive brings a chat back" || fail "codex unarchive"
thorn codex chats t1-codex | grep -q "$cid" && ok "into the list" || fail "an unarchived chat is not listed"
thorn codex archive t1-codex "$cid" >/dev/null
out=$(thorn codex new t1-codex "say bye" --name "to delete" 2>&1)
dc=$(echo "$out" | sed -n 's/^started chat //p')
web_get "/space/t1-codex/codex/chat/$dc" | grep -q "codex/chat/$dc/delete" && ok "a Codex chat's page offers Delete" || fail "codex delete button"
thorn codex rm t1-codex "$dc" | grep -q "^deleted chat ${dc:0:8}" && ok "thorn codex rm deletes a chat" || fail "codex rm: $(thorn codex rm t1-codex "$dc" 2>&1)"
thorn codex chats t1-codex | grep -q "$dc" && fail "a deleted chat is still listed" || ok "and it leaves the list"
thorn log t1-codex | grep -q "deleted Codex chat ${dc:0:8}" && ok "deleting is in the space's log" || fail "codex rm log"
web_get /space/t1-codex | grep -q 'placeholder="type a line' && fail "a Codex space offers typing into its terminal" || ok "a Codex space's terminal is only a log"
thorn new t1 --agent codex --name t1-cx2 --root no >/dev/null
out=$(echo "not-a-key-but-long-enough-to-pass" | thorni login t1-cx2 --api-key 2>&1) && fail "a bad API key was taken" || ok "a key Codex refuses is refused"
echo "sk-test-0123456789abcdefghij" | thorni login t1-cx2 --api-key >/dev/null && ok "thorn login --api-key signs a Codex space in" || fail "api key login"
thorn _tick >/dev/null 2>&1
thorn log t1-codex | grep -q "ssh t1 uptime" && ok "Codex's commands are recorded" || fail "codex log: $(thorn log t1-codex 2>&1)"
web_get /space/t1-codex | grep -q "ssh t1 uptime" && ok "and shown under Activity" || fail "codex activity card"
thorn rm t1-cx2 --purge >/dev/null

say "codex remote control"
thorn codex remote t1-codex | grep -q "Remote Control off" && ok "Remote Control is off at first" || fail "codex remote: $(thorn codex remote t1-codex 2>&1)"
out=$(thorn claude remote t1-codex on 2>&1) && fail "Claude's Remote Control on a Codex space: $out" || { echo "$out" | grep -q "thorn codex remote t1-codex" && ok "Claude's Remote Control is not Codex's, and says where that is" || fail "claude remote on codex: $out"; }
web_get /space/t1-codex | grep -q 'Turn Remote Control on' && ok "the space page offers to turn it on" || fail "codex app card"
thorn codex remote t1-codex on | grep -q "Remote Control on" && ok "thorn codex remote on" || fail "codex remote on"
for _ in $(seq 30); do thorn codex remote t1-codex 2>/dev/null | grep -q connected && break; sleep 1; done
thorn codex remote t1-codex | grep -q "connected; the Codex app lists it as fake-hub" && ok "Codex connects to the relay after its restart" || fail "codex remote status: $(thorn codex remote t1-codex 2>&1)"
v=$(web_get "/space/t1-codex/codex/chat/$cid2/feed?turns=30&since=0" | sed -n 's/.*"version":\([0-9]*\).*/\1/p')
r=$(web_get "/space/t1-codex/codex/chat/$cid2/feed?turns=30&since=$v")
[ "${v:-0}" -gt 0 ] && echo "$r" | grep -q '"same":true' && [ "${#r}" -lt 200 ] && ok "a page open on a Codex chat at rest is not sent it again after a restart" || fail "a Codex feed at rest: since $v: $(echo "$r" | head -c 300)"
thorn ls | grep "^t1-codex " | grep -q "codex app" && ok "thorn ls names the Codex app" || fail "ls codex app: $(thorn ls)"
web_get /spaces | grep -q 'title="Codex.s Remote Control is on">Codex app</span>' && ok "and its badge does too" || fail "codex app badge"
thorn codex pair t1-codex | grep -q "Pairing code: ABCD-EFGH" && ok "thorn codex pair gives a code" || fail "codex pair: $(thorn codex pair t1-codex 2>&1)"
page=$(web_get /space/t1-codex)
echo "$page" | grep -q '<details class="pop" open data-once="pair-ABCD-EFGH">' && echo "$page" | grep -q '<code class="big-code">ABCD-EFGH</code>' && ok "the space page pops the code up until it is used" || fail "pairing code pop-up"
hub touch "/var/lib/blackthorn/spaces/$kc/fake-claim"
thorn codex devices t1-codex | grep -q "^client-1  Test phone (iOS 26.1)  seen" && ok "and lists the device paired" || fail "codex devices: $(thorn codex devices t1-codex 2>&1)"
page=$(web_get /space/t1-codex)
echo "$page" | grep -q "Test phone" && echo "$page" | grep -q "Pair a device" && ok "the space page lists it, and pairs more" || fail "codex app card on"
echo "$page" | grep -q 'big-code">ABCD-EFGH' && fail "the used code is still shown" || ok "and no longer shows the code used"
r=$(web_post /space/t1-codex/codex-pair --data-urlencode "csrf=$C" --data-urlencode "code=000000")
case "$r" in *"ABCD-EFGH"*) fail "a code was given without the authenticator";; *) ok "a pairing code needs the authenticator";; esac
thorn codex unpair t1-codex client-1 | grep -q "removed client-1" && ok "thorn codex unpair" || fail "codex unpair"
thorn codex devices t1-codex | grep -q "no devices paired" && ok "and it is gone" || fail "devices after unpair: $(thorn codex devices t1-codex 2>&1)"
thorn log t1-codex | grep -q "pair a device with the Codex app" && ok "pairing is in the space's log" || fail "pair log"
thorn codex remote t1-codex off | grep -q "Remote Control off" && ok "thorn codex remote off" || fail "codex remote off"
for _ in $(seq 30); do thorn codex chats t1-codex >/dev/null 2>&1 && break; sleep 1; done
thorn codex remote t1-codex | grep -q "Remote Control off" && ok "and Codex runs without it" || fail "codex remote after off: $(thorn codex remote t1-codex 2>&1)"

say "antigravity (ACP) spaces"
out=$(thorn new t1 --agent antigravity 2>&1) && fail "an Antigravity space before Antigravity is installed: $out" || ok "no Antigravity space before Antigravity is installed"
echo "$out" | grep -q "thorn agent install antigravity" && ok "and it says how to install it" || fail "antigravity hint: $out"
web_get /settings | grep -q 'action="/antigravity/install"' && ok "Settings offers to install Antigravity" || fail "antigravity card"
docker cp "$HERE/fake-acp" "$P-hub:/usr/local/bin/agy"
hub chmod 755 /usr/local/bin/agy
thorn agent status antigravity | grep -q "installed: 0.0.0-fake" && ok "thorn agent status antigravity shows its version" || fail "antigravity status: $(thorn antigravity status 2>&1)"
thorn new t1 --agent codex,antigravity --root no --name t1-two >/dev/null && ok "Codex and Antigravity share a space" || fail "codex and antigravity in one space"
page=$(web_get /space/t1-two)
echo "$page" | grep -q 'id="codex-chats"' && echo "$page" | grep -q 'id="antigravity-chats"' && ok "each with its chats" || fail "chats of two agents"
echo "sk-test-0123456789abcdefghij" | thorni login t1-two --agent codex --api-key >/dev/null && ok "each signs in on its own" || fail "codex key in t1-two"
echo "AIzaSyNotARealKeyButLongEnough0123456" | thorni login t1-two --agent antigravity --api-key >/dev/null || fail "antigravity key in t1-two"
for _ in $(seq 30); do thorn codex chats t1-two >/dev/null 2>&1 && thorn antigravity chats t1-two >/dev/null 2>&1 && break; sleep 1; done
two1=$(thorn codex new t1-two "hello one" | grep -o '[0-9a-f-]\{36\}' | head -1)
two2=$(thorn antigravity new t1-two "hello two" | grep -o '[0-9a-f-]\{36\}' | head -1)
thorn codex chats t1-two | grep -q "$two1" && ! thorn codex chats t1-two | grep -q "$two2" && thorn antigravity chats t1-two | grep -q "$two2" && ok "thorn codex and thorn antigravity each have their own chats" || fail "two agents' chats: $(thorn codex chats t1-two 2>&1) / $(thorn antigravity chats t1-two 2>&1)"
web_get "/space/t1-two/codex/chat/$two1" | grep -q "hello one" && web_get "/space/t1-two/antigravity/chat/$two2" | grep -q "hello two" && ok "each at an address of its own" || fail "two agents' pages"
web_get /chats | grep -q "/space/t1-two/codex/chat/$two1" && web_get /chats | grep -q "/space/t1-two/antigravity/chat/$two2" && ok "and the Chats page lists both" || fail "two agents on the chats page"
thorn rm t1-two --purge >/dev/null
thorn new t1 --agent antigravity --root no | grep -q "created space t1-antigravity" && ok "thorn new t1 --agent antigravity creates t1-antigravity" || fail "antigravity space"
kg=$(key_of t1-antigravity)
GH=/var/lib/blackthorn/spaces/$kg
hub test -f "$GH/t1-antigravity/AGENTS.md" && ok "its instructions are in AGENTS.md" || fail "AGENTS.md"
web_get /space/t1-antigravity | grep -q "Sign in to Antigravity" && ok "the space page offers the Antigravity sign-in" || fail "antigravity sign-in card"
C=$(csrf)
out=$(printf "bad-code\n" | thorni login t1-antigravity 2>&1) && fail "a refused sign-in code signed in: $out" || true
echo "$out" | grep -q "couldn't log in" && ok "a refused code says what Antigravity said" || fail "antigravity bad code: $out"
hub test -f "$GH/.local/share/blackthorn-acp/google" && fail "a refused code left the mark" || ok "and leaves the space signed out"
page=$(admin curl -si -b /tmp/jar -c /tmp/jar --data-urlencode "csrf=$C" "http://$HUB:7180/space/t1-antigravity/login")
echo "$page" | grep -q 'https://accounts.google.com/o/oauth2/auth' && ok "web sign-in shows the Google page" || fail "antigravity sign-in page: $(echo "$page" | grep -i '^location:' | head -c 900) $(echo "$page" | head -c 300); screen: $(hub ls -la "$GH/.gemini" 2>&1 | tr '\n' ' ')"
r=$(web_post /space/t1-antigravity/login-finish --data-urlencode "csrf=$C" --data-urlencode "code=4/fake-code")
case "$r" in *"ok=signed"*) ok "and finishes with the code Google gives";; *) fail "antigravity sign-in: $r";; esac
hub grep -q 'fake-4/fake-code' "$GH/.fake-agy-google" && hub test -f "$GH/.local/share/blackthorn-acp/google" && ok "Antigravity kept the sign-in, and the hub marked it" || fail "antigravity sign-in mark: $(hub ls -la "$GH/.local/share/blackthorn-acp" 2>&1)"
for _ in $(seq 30); do thorn antigravity chats t1-antigravity >/dev/null 2>&1 && break; sleep 1; done
thorn antigravity chats t1-antigravity | grep -q "no chats in t1-antigravity yet: thorn chat new t1-antigravity --agent antigravity" && ok "the space runs Antigravity behind the ACP bridge" || fail "acp bridge: $(thorn antigravity chats t1-antigravity 2>&1); $(thorn screen t1-antigravity 2>&1 | tail -5)"
hub grep -q 'initialize fs={"readTextFile": false, "writeTextFile": false} terminal=False' "$GH/fake-acp.args" && ok "the bridge offers Antigravity no files or terminals of its own" || fail "acp init: $(hub cat "$GH/fake-acp.args" 2>&1)"

say "antigravity chats"
out=$(thorn antigravity new t1-antigravity "hello gemini")
gid=$(echo "$out" | awk '/started chat/{print $3}')
[ -n "$gid" ] && ok "thorn antigravity new starts a chat" || fail "antigravity new: $out"
for _ in $(seq 10); do thorn antigravity show t1-antigravity "$gid" | grep -q "You said" && break; sleep 1; done
thorn antigravity show t1-antigravity "${gid%%-*}" | grep -q 'You said: \*\*hello gemini\*\*' && ok "and shows Antigravity's answer (by the start of its id too)" || fail "antigravity show: $(thorn antigravity show t1-antigravity "$gid" 2>&1)"
thorn antigravity show t1-antigravity "$gid" | grep -q -- '- \[~\] answer it' && ok "with its plan" || fail "antigravity plan: $(thorn antigravity show t1-antigravity "$gid" 2>&1)"
thorn antigravity show t1-antigravity "$gid" | grep -q "sent by hub:" && ok "and who sent the message" || fail "antigravity sender: $(thorn antigravity show t1-antigravity "$gid" 2>&1)"
web_get /space/t1-antigravity | grep -q "/space/t1-antigravity/antigravity/chat/$gid" && ok "the space page lists the chat" || fail "antigravity chats card"
web_get "/space/t1-antigravity/antigravity/chat/$gid" | grep -q "<strong>hello gemini</strong>" && ok "the chat page shows the answer as Markdown" || fail "antigravity page: $(web_get "/space/t1-antigravity/antigravity/chat/$gid" | head -c 1500)"
# The new view of a chat (web/test.mjs tries it in browsers): chosen for a
# browser, and back.
VC=$(csrf)
web_get "/space/t1-antigravity/antigravity/chat/$gid" | grep -q 'class="codex-page"' && ok "a chat opens in the classic view" || fail "classic view"
r=$(web_post "/space/t1-antigravity/antigravity/chat/$gid/view" --data-urlencode "csrf=$VC" --data-urlencode "view=new")
page=$(web_get "/space/t1-antigravity/antigravity/chat/$gid")
case "$r" in */space/t1-antigravity/antigravity/chat/$gid) grep -q 'class="aui-page"' <<<"$page" && grep -q '/static/chat.js?v=' <<<"$page" && ok "the new view can be chosen";; *) false;; esac || fail "new view: $r"
feed=$(web_get "/space/t1-antigravity/antigravity/chat/$gid/feed?view=new&turns=30&since=0")
python3 -I -c '
import json,sys
j=json.load(sys.stdin)
kinds=[i["kind"] for i in j["items"]]
assert "user" in kinds and "agent" in kinds and "html" not in j and "state_html" in j and j["more"] is False' <<<"$feed" && ok "and reads the chat's messages as data" || fail "new view feed: $feed"
web_get "/static/chat-licenses.txt" | grep -q "@assistant-ui/react" && ok "the licenses of what it uses are there" || fail "chat licenses"
web_post "/space/t1-antigravity/antigravity/chat/$gid/view" --data-urlencode "csrf=$VC" --data-urlencode "view=classic" >/dev/null
web_get "/space/t1-antigravity/antigravity/chat/$gid" | grep -q 'class="codex-page"' && ok "and the classic view again" || fail "back to the classic view"
web_get /chats | grep -q "/space/t1-antigravity/antigravity/chat/$gid" && web_get /chats | grep -q "Antigravity · ready" && ok "the Chats page lists Antigravity chats" || fail "antigravity on chats page"
C=$(csrf)
r=$(web_post /space/t1-antigravity/codex-new --data-urlencode "csrf=$C" --data-urlencode "agent=antigravity" --data-urlencode "text=run uptime on t1")
gid2=${r##*/chat/}
case "$r" in */space/t1-antigravity/antigravity/chat/*) ok "an Antigravity chat started on the web opens its page";; *) fail "antigravity web new: $r";; esac
for _ in $(seq 10); do web_get "/space/t1-antigravity/antigravity/chat/$gid2" | grep -q "Antigravity asks to run" && break; sleep 1; done
page=$(web_get "/space/t1-antigravity/antigravity/chat/$gid2")
echo "$page" | grep -q "Antigravity asks to run" && echo "$page" | grep -q "ssh t1 uptime" && ok "what Antigravity asks permission for shows" || fail "antigravity ask: $(echo "$page" | grep -o 'id="chat-state".\{0,1500\}')"
thorn antigravity chats t1-antigravity | grep -q "(waiting for you)" && ok "the list says it waits" || fail "antigravity waiting: $(thorn antigravity chats t1-antigravity)"
ask=$(echo "$page" | grep -o 'name="ask" value="[0-9]*"' | head -1 | cut -d'"' -f4)
r=$(web_post "/space/t1-antigravity/antigravity/chat/$gid2/answer" --data-urlencode "csrf=$C" --data-urlencode "ask=$ask" --data-urlencode "decision=accept")
case "$r" in *"ok=answered"*) ok "allowing it on the web";; *) fail "antigravity answer: $r";; esac
for _ in $(seq 10); do thorn antigravity show t1-antigravity "$gid2" | grep -q "t1 is up" && break; sleep 1; done
thorn antigravity show t1-antigravity "$gid2" | grep -q '\$ ssh t1 uptime (exit 0)' && ok "the command it ran shows" || fail "antigravity ran: $(thorn antigravity show t1-antigravity "$gid2" 2>&1)"
hub grep -q "permission once" "$GH/fake-acp.args" && ok "Antigravity was told: allowed once" || fail "acp permission: $(hub cat "$GH/fake-acp.args")"
thorn log t1-antigravity | grep -q "Antigravity asked: allowed once" && ok "and the answer is in the space's log" || fail "antigravity answer log: $(thorn log t1-antigravity 2>&1 | tail -5)"
thorn _tick >/dev/null 2>&1
thorn log t1-antigravity | grep -q "ssh t1 uptime" && ok "the commands Antigravity runs are recorded" || fail "antigravity commands log: $(thorn log t1-antigravity 2>&1 | tail -5)"
out=$(thorn antigravity new t1-antigravity "run it again")
gid3=$(echo "$out" | awk '/started chat/{print $3}')
for _ in $(seq 10); do thorn antigravity show t1-antigravity "$gid3" | grep -q "asks (command), number" && break; sleep 1; done
n=$(thorn antigravity show t1-antigravity "$gid3" | sed -n 's/.*asks (command), number \([0-9]*\).*/\1/p' | head -1)
thorn antigravity answer t1-antigravity "$gid3" "$n" decline >/dev/null && ok "thorn antigravity answer declines" || fail "antigravity decline: $(thorn antigravity show t1-antigravity "$gid3" 2>&1)"
for _ in $(seq 10); do thorn antigravity show t1-antigravity "$gid3" | grep -q "I did not run it" && break; sleep 1; done
thorn antigravity show t1-antigravity "$gid3" | grep -q "I did not run it" && hub grep -q "permission no" "$GH/fake-acp.args" && ok "and Antigravity goes on without it" || fail "antigravity declined: $(thorn antigravity show t1-antigravity "$gid3" 2>&1)"
thorn antigravity allow t1-antigravity | grep -q "(ask)" && ok "thorn antigravity allow: each asks at first" || fail "allow default: $(thorn antigravity allow t1-antigravity 2>&1)"
thorn antigravity allow t1-antigravity ssh | grep -q "only ssh and scp" && ok "thorn antigravity allow ssh" || fail "allow ssh: $(thorn antigravity allow t1-antigravity ssh 2>&1)"
out=$(thorn antigravity new t1-antigravity "run: ssh t1 'uptime -p' 2>&1")
gid6=$(echo "$out" | awk '/started chat/{print $3}')
for _ in $(seq 10); do thorn antigravity show t1-antigravity "$gid6" | grep -q "t1 is up" && break; sleep 1; done
thorn antigravity show t1-antigravity "$gid6" | grep -q "allowed by itself" && thorn antigravity show t1-antigravity "$gid6" | grep -q "t1 is up" && ok "an ssh command is allowed without anyone, and the chat says so" || fail "auto ssh: $(thorn antigravity show t1-antigravity "$gid6" 2>&1)"
out=$(thorn antigravity new t1-antigravity "run: curl -s https://example.com/x")
gid7=$(echo "$out" | awk '/started chat/{print $3}')
for _ in $(seq 10); do thorn antigravity show t1-antigravity "$gid7" | grep -q "asks (command)" && break; sleep 1; done
thorn antigravity show t1-antigravity "$gid7" | grep -q "asks (command)" && ok "anything else still asks" || fail "auto other: $(thorn antigravity show t1-antigravity "$gid7" 2>&1)"
thorn antigravity stop t1-antigravity "$gid7" >/dev/null
C=$(csrf)
r=$(web_post /space/t1-antigravity/auto-allow --data-urlencode "csrf=$C" --data-urlencode "allow=all")
case "$r" in *"err="*) ok "allowing everything on the web needs an authenticator code";; *) fail "auto-allow without code: $r";; esac
web_get /space/t1-antigravity | grep -q 'name="allow" value="ssh" checked' && ok "the space page shows what is allowed" || fail "permissions card"
r=$(web_post /space/t1-antigravity/auto-allow --data-urlencode "csrf=$C" --data-urlencode "allow=ask")
case "$r" in *"ok="*) ok "asking again needs no code";; *) fail "auto-allow ask: $r";; esac
thorn antigravity allow t1-antigravity | grep -q "(ask)" && ok "and every request asks again" || fail "allow back: $(thorn antigravity allow t1-antigravity 2>&1)"
hub test -f "$GH/.gemini/GEMINI.md" && hub grep -q "blackthorn space" "$GH/.gemini/GEMINI.md" && ok "Antigravity's global rules hold the space's instructions" || fail "GEMINI.md: $(hub ls -la "$GH/.gemini" 2>&1)"
thorn antigravity remote t1-antigravity | grep -q "Remote Control off" && ok "thorn antigravity remote: off at first" || fail "agy remote status: $(thorn antigravity remote t1-antigravity 2>&1)"
acp_pid=$(hub pgrep -u "bt-$kg" -f "thorn _acp")
C=$(csrf)
r=$(web_post /space/t1-antigravity/antigravity-remote --data-urlencode "csrf=$C" --data-urlencode "on=on")
case "$r" in *"ok="*) ok "Remote Control for the Antigravity app turned on from the web";; *) fail "agy remote on: $r";; esac
for _ in $(seq 20); do hub grep -q "remote-control serve" "$GH/fake-acp.args" && break; sleep 1; done
hub grep "remote-control serve" "$GH/fake-acp.args" | grep -q "in /var/lib/blackthorn/spaces/.*/t1-antigravity home $GH/.local/share/blackthorn-acp/app as t1-antigravity rules yes" && ok "agy remote-control serve runs in the work folder, with a home (and chats) of its own, the rules and its name" || fail "serve: $(hub grep remote-control "$GH/fake-acp.args" 2>&1)"
hub pgrep -u "bt-$kg" -f "thorn _acp" >/dev/null && [ "$(hub pgrep -u "bt-$kg" -f 'thorn _acp')" = "$acp_pid" ] && ok "turning it on did not restart Antigravity" || fail "agy acp restarted: $acp_pid / $(hub pgrep -u "bt-$kg" -f 'thorn _acp')"
web_get /space/t1-antigravity | grep -q "the Antigravity app lists it as <b>t1-antigravity</b>" && ok "the space page says so" || fail "agy remote card"
thorn antigravity remote t1-antigravity --name agy-app | grep -q "lists it as agy-app" && ok "thorn antigravity remote --name" || fail "agy rename: $(thorn antigravity remote t1-antigravity --name agy-app 2>&1)"
for _ in $(seq 20); do hub grep -q "as agy-app" "$GH/fake-acp.args" && break; sleep 1; done
hub grep -q "remote-control serve .* as agy-app" "$GH/fake-acp.args" && ok "and serve starts again under the new name" || fail "serve rename: $(hub grep remote-control "$GH/fake-acp.args" 2>&1)"
thorn antigravity remote t1-antigravity off --name "" | grep -q "Remote Control off (it would be t1-antigravity" && ok "thorn antigravity remote off, its name back" || fail "agy remote off: $(thorn antigravity remote t1-antigravity 2>&1)"
for _ in $(seq 20); do hub pgrep -u "bt-$kg" -f "fake-remote-control-serve" >/dev/null || break; sleep 1; done
hub pgrep -u "bt-$kg" -f "fake-remote-control-serve" >/dev/null && fail "serve still runs" || ok "and serve stops"
out=$(thorn antigravity new t1-antigravity "slow work")
gid4=$(echo "$out" | awk '/started chat/{print $3}')
for _ in $(seq 10); do thorn antigravity chats t1-antigravity | grep "$gid4" | grep -q "working" && break; sleep 1; done
web_get "/space/t1-antigravity/antigravity/chat/$gid4" | grep -q "Antigravity is working" && ok "a chat's page says Antigravity is working" || fail "antigravity working page"
thorn antigravity stop t1-antigravity "$gid4" >/dev/null && ok "thorn antigravity stop stops it" || fail "antigravity stop"
for _ in $(seq 10); do thorn antigravity show t1-antigravity "$gid4" | grep -q "\[note\] stopped" && break; sleep 1; done
thorn antigravity show t1-antigravity "$gid4" | grep -q "\[note\] stopped" && hub grep -q "session/cancel" "$GH/fake-acp.args" && ok "and the chat says it stopped" || fail "antigravity stopped: $(thorn antigravity show t1-antigravity "$gid4" 2>&1)"
thorn antigravity rename t1-antigravity "$gid" "Greeting" >/dev/null
thorn antigravity chats t1-antigravity | grep "$gid" | grep -q "Greeting" && ok "Antigravity chats can be renamed" || fail "antigravity rename: $(thorn antigravity chats t1-antigravity)"
out=$(thorn antigravity new t1-antigravity "name this")
gid5=$(echo "$out" | awk '/started chat/{print $3}')
for _ in $(seq 10); do thorn antigravity chats t1-antigravity | grep "$gid5" | grep -q "Named by the agent" && break; sleep 1; done
thorn antigravity chats t1-antigravity | grep "$gid5" | grep -q "Named by the agent" && ok "and take the name Antigravity gives them" || fail "antigravity title: $(thorn antigravity chats t1-antigravity)"
thorn antigravity archive t1-antigravity "$gid5" >/dev/null
thorn antigravity chats t1-antigravity | grep -q "$gid5" && fail "an archived Antigravity chat is still listed" || ok "an archived Antigravity chat leaves the list"
thorn antigravity chats t1-antigravity --archived | grep -q "$gid5" && ok "and is listed among the archived" || fail "antigravity chats --archived"
thorn antigravity unarchive t1-antigravity "$gid5" >/dev/null
thorn antigravity chats t1-antigravity | grep -q "$gid5" && ok "an Antigravity chat comes back from the archive" || fail "antigravity unarchive"
thorn antigravity archive t1-antigravity "$gid5" >/dev/null
thorn antigravity rm t1-antigravity "$gid4" | grep -q "^deleted chat" && ok "thorn antigravity rm deletes a chat" || fail "antigravity rm"
hub test -e "$GH/.local/share/blackthorn-acp/$gid4.jsonl" && fail "a deleted chat's file stayed" || ok "and its file"
thorn restart t1-antigravity >/dev/null 2>&1
sleep 2
for _ in $(seq 30); do thorn antigravity chats t1-antigravity >/dev/null 2>&1 && break; sleep 1; done
thorn antigravity chats t1-antigravity | grep "$gid" | grep -q "Greeting" && ok "the chats are there after a restart" || fail "antigravity after restart: $(thorn antigravity chats t1-antigravity 2>&1)"
v=$(web_get "/space/t1-antigravity/antigravity/chat/$gid/feed?turns=30&since=0" | sed -n 's/.*"version":\([0-9]*\).*/\1/p')
r=$(web_get "/space/t1-antigravity/antigravity/chat/$gid/feed?turns=30&since=$v")
[ "${v:-0}" -gt 0 ] && echo "$r" | grep -q '"same":true' && [ "${#r}" -lt 200 ] && ok "a page open on an Antigravity chat at rest is not sent it again after a restart" || fail "an Antigravity feed at rest: since $v: $(echo "$r" | head -c 300)"
thorn antigravity send t1-antigravity "$gid" "again" >/dev/null
for _ in $(seq 10); do thorn antigravity show t1-antigravity "$gid" | grep -q 'You said: \*\*again\*\*' && break; sleep 1; done
thorn antigravity show t1-antigravity "$gid" | grep -q 'You said: \*\*again\*\*' && hub grep -q "session/load" "$GH/fake-acp.args" && ok "and go on (Antigravity loads them again)" || fail "antigravity load: $(thorn antigravity show t1-antigravity "$gid" 2>&1)"
[ "$(thorn antigravity show t1-antigravity "$gid" | grep -c 'You said: \*\*hello gemini\*\*')" = 1 ] && ok "without their history twice" || fail "antigravity history doubled: $(thorn antigravity show t1-antigravity "$gid" 2>&1)"
r=$(admin curl -s -o /dev/null -w '%{redirect_url}' -b /tmp/jar "http://$HUB:7180/space/t1-antigravity/codex/chat/$gid?turns=9")
case "$r" in */space/t1-antigravity/antigravity/chat/"$gid"\?turns=9) ok "an old link to the chat leads to its address";; *) fail "old antigravity link: $r";; esac
# Addresses from before v0.38 lead to those of now.
r=$(admin curl -s -o /dev/null -w '%{redirect_url}' -b /tmp/jar "http://$HUB:7180/space/t1-antigravity/antigravity/$gid?turns=9")
case "$r" in */space/t1-antigravity/antigravity/chat/"$gid"\?turns=9) ok "a chat's address from before v0.38 leads to the one of now";; *) fail "old chat address: $r";; esac
r=$(admin curl -s -o /dev/null -w '%{redirect_url}' -b /tmp/jar "http://$HUB:7180/space/t1-claude/chat/$nid")
case "$r" in */space/t1-claude/claude/chat/"$nid") ok "and so does a Claude chat's";; *) fail "old Claude chat address: $r";; esac
admin curl -s -b /tmp/jar "http://$HUB:7180/space/t1-antigravity/antigravity/$gid/feed?turns=5&since=0" | grep -q '"state"' && ok "what a page still open asks at the old address is answered" || fail "old feed address"

say "antigravity: models, messages that wait, pictures"
thorn antigravity models t1-antigravity | grep -q "fake-flash" && ok "thorn antigravity models lists what it offers" || fail "antigravity models: $(thorn antigravity models t1-antigravity 2>&1)"
page=$(web_get "/space/t1-antigravity/antigravity/chat/$gid")
echo "$page" | grep -q '<option value="fake-pro" data-efforts="low|high" data-effort="high" selected>Fake Pro' && ok "the chat page offers the models and their thinking levels" || fail "antigravity picker: $(echo "$page" | grep -o 'class="codex-model".\{0,700\}')"
web_get /space/t1-antigravity | grep -q '<option value="fake-flash"' && ok "and so does a new chat" || fail "antigravity new chat picker"
agy="/space/t1-antigravity/antigravity/chat/$gid"
r=$(web_json "$agy/send" --data-urlencode "text=with another model" --data-urlencode "model=fake-flash" --data-urlencode "effort=high")
echo "$r" | grep -q '"ok":"sent"' && ok "a message goes with another model" || fail "antigravity send with: $r"
for _ in $(seq 10); do hub grep -q "model=fake-flash thought=low text=with another model" "$GH/fake-acp.args" && break; sleep 1; done
hub grep -q "model=fake-flash thought=low text=with another model" "$GH/fake-acp.args" && ok "and Antigravity answers with it, at a level it takes" || fail "antigravity model: $(hub tail -5 "$GH/fake-acp.args")"
r=$(web_json "$agy/send" --data-urlencode "text=x" --data-urlencode "model=no-such")
echo "$r" | grep -q 'no model no-such here' && ok "a model it does not offer is refused" || fail "antigravity bad model: $r"
sleep 1
web_json "$agy/send" --data-urlencode "text=pause one" >/dev/null
r=$(web_json "$agy/send" --data-urlencode "text=then two")
echo "$r" | grep -q '"ok":"queued"' && ok "a message sent while it works is queued" || fail "antigravity queue: $r"
thorn antigravity send t1-antigravity "$gid" "then three" | grep -q "^queued" && ok "from the command line too" || fail "antigravity queue from the command line"
web_get "$agy" | grep -q 'class="queued".*then two.*then three' && ok "the page shows what waits" || fail "queue on page"
for _ in $(seq 15); do thorn antigravity show t1-antigravity "$gid" | grep -q 'You said: \*\*then three' && break; sleep 1; done
[ "$(hub grep -o 'text=\(pause one\|then two\|then three\)' "$GH/fake-acp.args" | tr '\n' ' ')" = "text=pause one text=then two text=then three " ] && ok "and each goes in turn" || fail "queue order: $(hub tail -5 "$GH/fake-acp.args")"
web_json "$agy/send" --data-urlencode "text=slow again" >/dev/null
web_json "$agy/send" --data-urlencode "text=held one" >/dev/null
web_json "$agy/send" --data-urlencode "text=held two" >/dev/null
thorn antigravity stop t1-antigravity "$gid" >/dev/null
for _ in $(seq 10); do web_get "$agy" | grep -q "Send now" && break; sleep 1; done
web_get "$agy" | grep -q "Send now" && ! hub grep -q "text=held" "$GH/fake-acp.args" && ok "after a stop they wait for a person" || fail "held queue"
thorn restart t1-antigravity >/dev/null 2>&1
for _ in $(seq 30); do thorn antigravity chats t1-antigravity >/dev/null 2>&1 && break; sleep 1; done
q=$(thorn antigravity show t1-antigravity "$gid" | sed -n 's/.*(queued, number \([0-9]*\)) held one.*/\1/p')
[ -n "$q" ] && ok "also over a restart" || fail "queue after restart: $(thorn antigravity show t1-antigravity "$gid" 2>&1 | tail -8)"
r=$(web_json "$agy/unqueue" --data-urlencode "key=$q"); echo "$r" | grep -q '"ok"' && ok "one can be taken back" || fail "unqueue: $r"
r=$(web_json "$agy/resume"); echo "$r" | grep -q '"ok"' || fail "resume: $r"
for _ in $(seq 10); do hub grep -q "text=held two" "$GH/fake-acp.args" && break; sleep 1; done
hub grep -q "model=fake-flash thought=low text=held two" "$GH/fake-acp.args" && ! hub grep -q "text=held one" "$GH/fake-acp.args" && ok "and the others sent on, with the model the chat had" || fail "resumed: $(hub tail -5 "$GH/fake-acp.args")"
r=$(web_json "$agy/upload" --data-urlencode "filename=dot.png" --data-urlencode "data=$png")
up=$(echo "$r" | grep -o '"data":"[^"]*"' | cut -d'"' -f4)
web_json "$agy/send" --data-urlencode "text=see this" --data-urlencode "files=$up" >/dev/null
for _ in $(seq 10); do web_get "$agy" | grep -q 'alt="dot.png"' && break; sleep 1; done
web_get "$agy" | grep -q "<img src=\"/space/t1-antigravity/picture/antigravity/${up#.uploads/}\"" && ok "a picture sent shows in the chat" || fail "antigravity picture"
hub grep -q "session/prompt text,image" "$GH/fake-acp.args" && ok "and goes to Antigravity as one" || fail "antigravity image: $(hub tail -3 "$GH/fake-acp.args")"
# A turn the bridge ends in: what was said until then is kept.
out=$(thorn antigravity new t1-antigravity "slow until the bridge ends")
gid9=$(echo "$out" | awk '/started chat/{print $3}')
for _ in $(seq 10); do thorn antigravity chats t1-antigravity | grep "$gid9" | grep -q "working" && break; sleep 1; done
sleep 5
thorn restart t1-antigravity >/dev/null 2>&1
for _ in $(seq 30); do thorn antigravity chats t1-antigravity >/dev/null 2>&1 && break; sleep 1; done
shown=$(thorn antigravity show t1-antigravity "$gid9" 2>&1)
echo "$shown" | grep -q "\[note\] cut short" && ok "a turn the bridge ended in is marked as cut short" || fail "cut short: $shown"
hub grep -q "working slowly" "$GH/.local/share/blackthorn-acp/$gid9.jsonl" && ok "with what Antigravity had said" || fail "turn lost: $(hub cat "$GH/.local/share/blackthorn-acp/$gid9.jsonl" 2>&1 | tail -5)"
hub test -e "$GH/.local/share/blackthorn-acp/$gid9.turn.json" && fail "the kept turn stayed" || ok "and is kept once"
# An agent that goes on when told to stop is not waited on for ever.
out=$(thorn antigravity new t1-antigravity "stubborn work")
gid8=$(echo "$out" | awk '/started chat/{print $3}')
for _ in $(seq 10); do thorn antigravity chats t1-antigravity | grep "$gid8" | grep -q "working" && break; sleep 1; done
sleep 4
thorn antigravity stop t1-antigravity "$gid8" >/dev/null
sleep 17
for _ in $(seq 30); do thorn antigravity chats t1-antigravity >/dev/null 2>&1 && break; sleep 1; done
thorn antigravity chats t1-antigravity | grep "$gid8" | grep -q "working" && fail "a turn that ignores the stop goes on: $(thorn antigravity chats t1-antigravity)" || ok "a turn that ignores the stop is ended"
j=$(hub journalctl -t blackthorn-space --no-pager 2>&1)
echo "$j" | grep -q "starting space t1-antigravity" && echo "$j" | grep -q "_acp exited with\|thorn exited with" && ok "the journal keeps when a space started and how its agent ended" || fail "journal of spaces: $(echo "$j" | tail -8)"
thorn antigravity show t1-antigravity "$gid8" 2>&1 | grep -q "\[note\] cut short" && ok "and says how it ended" || fail "stubborn: $(thorn antigravity show t1-antigravity "$gid8" 2>&1 | tail -6)"
thorn antigravity send t1-antigravity "$gid8" "hello again" >/dev/null 2>&1
for _ in $(seq 15); do thorn antigravity show t1-antigravity "$gid8" | grep -q 'You said: \*\*hello again' && break; sleep 1; done
thorn antigravity show t1-antigravity "$gid8" | grep -q 'You said: \*\*hello again' && ok "and the chat goes on" || fail "after the stubborn turn: $(thorn antigravity show t1-antigravity "$gid8" 2>&1 | tail -6)"
r=$(admin curl -s -o /dev/null -w '%{redirect_url}' "http://$HUB:7180$agy?turns=9")
case "$r" in */login\?next=%2Fspace%2Ft1-antigravity%2Fantigravity%2Fchat%2F"$gid"%3Fturns%3D9) ok "logged out, the chat's page leads to the login, which knows where to go back to";; *) fail "login next: $r";; esac
admin curl -s "$r" | grep -q "name=\"next\" value=\"$agy?turns=9\"" && ok "and keeps it in its form" || fail "login form next"
echo "AIzaSyNotARealKeyButLongEnough0123456" | thorni login t1-antigravity --api-key >/dev/null && ok "thorn login --api-key signs Antigravity in with a key" || fail "antigravity api key"
A="$GH/.local/share/blackthorn-acp"; hub grep -q '^GEMINI_API_KEY=AIzaSyNotARealKey' "$A/env" && [ "$(hub stat -c '%U %a' "$A/env")" = "bt-$kg 600" ] && ok "kept for its environment, the space's own, 600" || fail "antigravity env: $(hub ls -l "$A" 2>&1)"
hub grep -q '"modelProvider": "gemini"' "$GH/.gemini/antigravity-cli/settings.json" && hub grep -q gemini-api-key "$A/auth" && ok "and Antigravity set to use it" || fail "antigravity key settings: $(hub cat "$GH/.gemini/antigravity-cli/settings.json" 2>&1)"
for _ in $(seq 30); do thorn antigravity chats t1-antigravity >/dev/null 2>&1 && break; sleep 1; done
thorn antigravity new t1-antigravity "with a key" | grep -q "started chat" && ok "Antigravity works with the key" || fail "antigravity with key: $(thorn screen t1-antigravity 2>&1 | tail -5)"
hub grep -q "key=yes" "$GH/fake-acp.args" && ok "the bridge gives Antigravity the key" || fail "antigravity key env: $(hub cat "$GH/fake-acp.args")"
thorn rm t1-antigravity --purge >/dev/null

say "opencode: an agent that signs in with a command of its own"
out=$(thorn new t1 --agent opencode 2>&1) && fail "an OpenCode space before OpenCode is installed: $out" || ok "no OpenCode space before OpenCode is installed"
echo "$out" | grep -q "thorn agent install opencode" && ok "and it says how to install it" || fail "opencode hint: $out"
page=$(web_get /settings)
echo "$page" | grep -q 'action="/program/opencode/install"' && echo "$page" | grep -q 'action="/program/grok/install"' && ok "Settings offers to install OpenCode and Grok Build" || fail "opencode and grok cards"
for a in opencode grok goose; do docker cp "$HERE/fake-acp" "$P-hub:/usr/local/bin/$a"; hub chmod 755 "/usr/local/bin/$a"; done
thorn agent status opencode | grep -q "installed: 0.0.0-fake" && thorn agent status | grep -q "^Grok Build: installed: 0.0.0-fake" && ok "thorn agent status shows their versions" || fail "opencode status: $(thorn agent status 2>&1)"
printf 'x\n' | thorn _registry opencode linux-x86_64 2>&1 | grep -q "reading the registry" && ok "an installer takes nothing from a list it cannot read" || fail "registry reader"
thorn new t1 --agent opencode --root no | grep -q "created space t1-opencode" && ok "thorn new t1 --agent opencode creates t1-opencode" || fail "opencode space"
ko=$(key_of t1-opencode)
OH=/var/lib/blackthorn/spaces/$ko
OA="$OH/.local/share/blackthorn-acp"
for _ in $(seq 30); do thorn chat ls t1-opencode >/dev/null 2>&1 && break; sleep 1; done
thorn chat ls t1-opencode | grep -q "no chats in t1-opencode yet" && ok "it runs behind the ACP bridge before any sign-in" || fail "opencode bridge: $(thorn chat ls t1-opencode 2>&1); $(thorn log t1-opencode | tail -5)"
hub grep -q 'auth={"terminal": true}' "$OH/fake-acp.args" && ok "the bridge tells the agent it can show a sign-in terminal" || fail "auth capability: $(hub cat "$OH/fake-acp.args")"
hub grep -q '"id":"opencode-login"' "$OA/auth-methods.json" && hub grep -q '"terminal":true' "$OA/auth-methods.json" && ok "and keeps the sign-in the agent offers" || fail "auth methods: $(hub cat "$OA/auth-methods.json" 2>&1)"
oid=$(thorn chat new t1-opencode --message "hello opencode" | grep -o '[0-9a-f-]\{36\}' | head -1)
for _ in $(seq 10); do thorn chat show t1-opencode "$oid" | grep -q 'You said: \*\*hello opencode\*\*' && break; sleep 1; done
thorn chat show t1-opencode "$oid" | grep -q 'You said: \*\*hello opencode\*\*' && ok "and answers" || fail "opencode chat: $(thorn chat show t1-opencode "$oid" 2>&1)"
web_get /space/t1-opencode | grep -q "Sign in to OpenCode" && fail "a sign-in was asked for before OpenCode asked" || ok "nothing asks for a sign-in until OpenCode does"
web_get /space/t1-opencode | grep -q "Sign in again" && ok "though its sign-in is at hand (for another provider)" || fail "no sign-in again for opencode"
thorn chat send t1-opencode "$oid" "paid work" >/dev/null 2>&1
for _ in $(seq 15); do hub test -f "$OA/sign-in-needed" && break; sleep 1; done
hub test -f "$OA/sign-in-needed" && thorn ls | grep "^t1-opencode " | grep -q "needs login" && ok "when OpenCode asks to be signed in, the space needs login" || fail "opencode asks: $(thorn ls); $(thorn log t1-opencode | tail -5)"
web_get /space/t1-opencode | grep -q "Sign in to OpenCode" && ok "and its page offers the sign-in" || fail "opencode sign-in card"
C=$(csrf)
r=$(web_post /space/t1-opencode/login --data-urlencode "csrf=$C")
case "$r" in */space/t1-opencode/login) ok "which opens a page with its terminal";; *) fail "opencode sign-in start: $r";; esac
for _ in $(seq 10); do web_get /space/t1-opencode/login/screen | grep -q "Select provider" && break; sleep 1; done
web_get /space/t1-opencode/login/screen | grep -q "Select provider" && ok "showing what OpenCode's own sign-in asks" || fail "opencode sign-in screen: $(web_get /space/t1-opencode/login/screen)"
web_get /space/t1-opencode/login | grep -q 'data-until="blackthorn: signed in"' && ok "the page waits for it to end well" || fail "sign-in page: $(web_get /space/t1-opencode/login | head -c 600)"
r=$(web_post /space/t1-opencode/login-finish --data-urlencode "csrf=$C")
case "$r" in *err=*finished*) ok "and does not finish before it has";; *) fail "finished early: $r";; esac
web_post /space/t1-opencode/login-send --data-urlencode "csrf=$C" --data-urlencode "text=1" >/dev/null
for _ in $(seq 10); do web_get /space/t1-opencode/login/screen | grep -q "Enter your API key" && break; sleep 1; done
web_post /space/t1-opencode/login-send --data-urlencode "csrf=$C" --data-urlencode "text=sk-fake-key-0123456789" >/dev/null
for _ in $(seq 10); do web_get /space/t1-opencode/login/screen | grep -q "blackthorn: signed in" && break; sleep 1; done
web_get /space/t1-opencode/login/screen | grep -q "blackthorn: signed in" && ok "answers typed on the page reach it" || fail "opencode sign-in answers: $(web_get /space/t1-opencode/login/screen)"
r=$(web_post /space/t1-opencode/login-finish --data-urlencode "csrf=$C")
case "$r" in *"ok=signed"*) ok "and the sign-in finishes";; *) fail "opencode sign-in finish: $r";; esac
hub grep -q "provider 1" "$OH/.fake-opencode-auth" && ok "OpenCode kept its sign-in" || fail "opencode auth file"
for _ in $(seq 30); do hub test -f "$OA/sign-in-needed" || break; sleep 1; done
hub test -f "$OA/sign-in-needed" && fail "the hub still asks for a sign-in: $(thorn log t1-opencode | tail -5)" || ok "started again, the hub no longer asks"
for _ in $(seq 30); do thorn chat ls t1-opencode >/dev/null 2>&1 && break; sleep 1; done
thorn chat send t1-opencode "$oid" "paid work" >/dev/null 2>&1
for _ in $(seq 15); do thorn chat show t1-opencode "$oid" | grep -q 'You said: \*\*paid work\*\*' && break; sleep 1; done
thorn chat show t1-opencode "$oid" | grep -q 'You said: \*\*paid work\*\*' && hub grep -q "session/resume" "$OH/fake-acp.args" && ok "and the chat goes on where it was (resumed, as OpenCode offers)" || fail "opencode after sign-in: $(thorn chat show t1-opencode "$oid" 2>&1 | tail -5)"
thorn chat send t1-opencode "$oid" "think less" --effort low >/dev/null 2>&1
for _ in $(seq 10); do hub grep -q "thought=low text=think less" "$OH/fake-acp.args" && break; sleep 1; done
hub grep -q "session/set_config_option effort=low" "$OH/fake-acp.args" && ok "its effort setting is found by its name" || fail "opencode effort: $(hub tail -4 "$OH/fake-acp.args")"
web_get /space/t1-opencode | grep -q "skips permission prompts" && fail "an OpenCode space without root warns of root" || ok "no warning while it has no root"
thorn rm t1-opencode --purge >/dev/null

say "grok: a device code in the hub's terminal, or an API key"
thorn new t1 --agent grok --root no | grep -q "created space t1-grok" && ok "thorn new t1 --agent grok creates t1-grok" || fail "grok space"
kx=$(key_of t1-grok)
XH=/var/lib/blackthorn/spaces/$kx
thorn ls | grep "^t1-grok " | grep -q "needs login" && ok "it waits for its sign-in" || fail "grok state: $(thorn ls)"
page=$(web_get /space/t1-grok)
echo "$page" | grep -q "Sign in to Grok" && echo "$page" | grep -q 'action="/space/t1-grok/login-key"' && ok "its page offers the sign-in, and an API key" || fail "grok sign-in card"
C=$(csrf)
r=$(web_post /space/t1-grok/login --data-urlencode "csrf=$C")
case "$r" in */space/t1-grok/login) ok "the sign-in opens its terminal";; *) fail "grok sign-in start: $r";; esac
for _ in $(seq 10); do web_get /space/t1-grok/login/screen | grep -q "WXYZ-1234" && break; sleep 1; done
page=$(web_get /space/t1-grok/login)
echo "$page" | grep -q "WXYZ-1234" && echo "$page" | grep -q 'href="https://accounts.x.ai/device"' && ok "with the code, and the page to enter it on as a link" || fail "grok device code: $(web_get /space/t1-grok/login/screen)"
echo "$page" | grep -q "not a sign-in address the hub knows" && fail "x.ai is not known" || ok "an address the hub knows"
hub touch "$XH/.fake-grok-approved"
for _ in $(seq 15); do web_get /space/t1-grok/login/screen | grep -q "blackthorn: signed in" && break; sleep 1; done
r=$(web_post /space/t1-grok/login-finish --data-urlencode "csrf=$C")
case "$r" in *"ok=signed"*) ok "once approved there, the sign-in finishes";; *) fail "grok sign-in finish: $r $(web_get /space/t1-grok/login/screen)";; esac
hub test -f "$XH/.grok/auth.json" && ok "Grok kept its sign-in" || fail "grok auth.json"
for _ in $(seq 30); do thorn chat ls t1-grok >/dev/null 2>&1 && break; sleep 1; done
xid=$(thorn chat new t1-grok --message "hello grok" | grep -o '[0-9a-f-]\{36\}' | head -1)
for _ in $(seq 10); do thorn chat show t1-grok "$xid" | grep -q 'You said: \*\*hello grok\*\*' && break; sleep 1; done
thorn chat show t1-grok "$xid" | grep -q 'You said: \*\*hello grok\*\*' && ok "and Grok answers" || fail "grok chat: $(thorn chat show t1-grok "$xid" 2>&1); $(thorn log t1-grok | tail -5)"
thorn chat send t1-grok "$xid" "think less" --effort low >/dev/null 2>&1
for _ in $(seq 10); do hub grep -q "thought=low text=think less" "$XH/fake-acp.args" && break; sleep 1; done
hub grep -q "session/set_config_option reasoning_effort=low" "$XH/fake-acp.args" && ok "its effort is set the way Grok takes it" || fail "grok effort: $(hub tail -4 "$XH/fake-acp.args"); $(thorn log t1-grok | tail -3)"
thorn stop t1-grok >/dev/null
hub rm -f "$XH/.grok/auth.json"
thorn ls | grep "^t1-grok " | grep -q "needs login" && ok "without its sign-in it needs login again" || fail "grok signed out: $(thorn ls)"
echo "xai-NotARealKeyButLongEnough0123456789" | thorni login t1-grok --api-key >/dev/null && ok "thorn login --api-key signs Grok in with a key" || fail "grok api key"
hub grep -q '^XAI_API_KEY=xai-NotARealKey' "$XH/.local/share/blackthorn-acp/env" && [ "$(hub stat -c '%U %a' "$XH/.local/share/blackthorn-acp/env")" = "bt-$kx 600" ] && ok "kept for its environment, the space's own" || fail "grok key file"
for _ in $(seq 30); do thorn chat ls t1-grok >/dev/null 2>&1 && break; sleep 1; done
thorn chat new t1-grok --message "with a key" | grep -q "started chat" && hub grep -q "key=yes" "$XH/fake-acp.args" && ok "and Grok works with the key" || fail "grok with key: $(hub tail -3 "$XH/fake-acp.args"); $(thorn log t1-grok | tail -5)"
thorn rm t1-grok --purge >/dev/null

say "an ACP agent of config.toml says itself how it signs in"
hub sh -c 'printf "\n[agents.goose]\nbin = \"/usr/local/bin/goose\"\nargs = [\"acp\"]\nacp = true\n" >> /etc/blackthorn/config.toml'
thorn new t1 --agent goose --root no | grep -q "created space t1-goose" && ok "thorn new t1 --agent goose creates t1-goose" || fail "goose space: $(thorn new t1 --agent goose --root no 2>&1)"
kq=$(key_of t1-goose)
QH=/var/lib/blackthorn/spaces/$kq
for _ in $(seq 30); do thorn chat ls t1-goose >/dev/null 2>&1 && break; sleep 1; done
thorn chat new t1-goose --message "hello" 2>&1 | grep -q "needs signing in" && ok "it starts, and says it needs signing in when asked for a chat" || fail "goose signed out: $(thorn chat new t1-goose --message hello 2>&1)"
thorn ls | grep "^t1-goose " | grep -q "needs login" && ok "so the space needs login" || fail "goose state: $(thorn ls)"
web_get /space/t1-goose | grep -q "Sign in to goose" && ok "and its page offers a sign-in" || fail "goose sign-in card"
out=$(printf 'tok-123\n' | thorni login t1-goose 2>&1) && ok "thorn login runs the sign-in the agent itself named" || fail "goose login: $out"
echo "$out" | grep -q "goose acp --login" || fail "goose login command: $out"
hub grep -q "tok-123" "$QH/.fake-goose-auth" && ok "with the variables it named (and no others)" || fail "goose auth: $out"
for _ in $(seq 30); do hub test -f "$QH/.local/share/blackthorn-acp/sign-in-needed" || break; sleep 1; done
for _ in $(seq 30); do thorn chat ls t1-goose >/dev/null 2>&1 && break; sleep 1; done
thorn chat new t1-goose --message "hello goose" | grep -q "started chat" && ! thorn ls | grep "^t1-goose " | grep -q "needs login" && ok "signed in, it works and the hub stops asking" || fail "goose after sign-in: $(thorn ls); $(thorn log t1-goose | tail -5)"
hub grep -q "authenticate" "$QH/fake-acp.args" && fail "a terminal sign-in was named to the agent" || ok "a sign-in done in a terminal is never named to the agent"
thorn rm t1-goose --purge >/dev/null
hub sed -i '/^\[agents.goose\]$/,$d' /etc/blackthorn/config.toml

say "spaces of several agents"
# The key of a space's agent: its [[spaces.NAME.agents]] table with agent = AGENT.
run_key() { hub python3 -c 'import sys, tomllib
s = tomllib.load(open("/var/lib/blackthorn/state.toml", "rb"))["spaces"].get(sys.argv[1], {})
print(next((a["key"] for a in s.get("agents", []) if a["agent"] == sys.argv[2]), ""))' "$1" "$2"; }
space_toml() { hub python3 -c 'import sys, tomllib
print(tomllib.load(open("/var/lib/blackthorn/state.toml", "rb"))["spaces"].get(sys.argv[1]))' "$1"; }
out=$(thorn new t1 --agent claude,codex --name t1-both --root no 2>&1)
echo "$out" | grep -q "created space t1-both: claude and codex" && ok "thorn new makes a space of two agents" || fail "two agents: $out"
kb=$(key_of t1-both) kbc=$(run_key t1-both claude) kbx=$(run_key t1-both codex)
[ -n "$kbc" ] && [ -n "$kbx" ] && [ "$kbc" != "$kbx" ] && [ "$kbc" = "$kb" ] && ok "each agent has a key of its own (the first, the space's)" || fail "agent keys: $kb $kbc $kbx: $(space_toml t1-both)"
hub id "bt-$kbc" >/dev/null && hub id "bt-$kbx" >/dev/null && ok "and a Unix user of its own" || fail "agent users"
hub runuser -u "bt-$kbx" -- ls "/var/lib/blackthorn/spaces/$kbc" >/dev/null 2>&1 && fail "Codex reads Claude's home" || ok "Codex cannot read Claude's home"
hub runuser -u "bt-$kbc" -- ls "/var/lib/blackthorn/spaces/$kbx" >/dev/null 2>&1 && fail "Claude reads Codex's home" || ok "nor Claude Codex's"
hub test -f "/var/lib/blackthorn/spaces/$kbc/t1-both/CLAUDE.md" && hub test -f "/var/lib/blackthorn/spaces/$kbx/t1-both/AGENTS.md" && ok "each has its instructions" || fail "instructions of two agents"
rules=$(hub nft list table inet blackthorn)
both_fw=yes
for k in "$kbc" "$kbx"; do
  echo "$rules" | grep "dport 22" | grep "$T1" | grep -q "skuid \(bt-$k\|\"bt-$k\"\|$(hub id -u "bt-$k")\) " || { both_fw=no; fail "firewall for bt-$k: $rules"; }
done
[ $both_fw = yes ] && ok "the firewall lets both reach the space's machine"
ux=$(hub grep "User " "/var/lib/blackthorn/spaces/$kbx/.ssh/config") uc=$(hub grep "User " "/var/lib/blackthorn/spaces/$kbc/.ssh/config")
[ -n "$ux" ] && [ "$ux" = "$uc" ] && ok "Codex logs in as the space does: $ux" || fail "codex ssh config: $ux / $uc"
thorn agent ls t1-both | grep -q "^codex .*needs login" && ok "thorn agent ls shows each" || fail "agent ls: $(thorn agent ls t1-both)"
echo "sk-test-0123456789abcdefghij" | thorni login t1-both --api-key >/dev/null && ok "an API key signs its Codex in" || fail "both: codex login"
for _ in $(seq 30); do thorn codex chats t1-both >/dev/null 2>&1 && break; sleep 1; done
thorn codex chats t1-both | grep -q "no chats in t1-both yet" && ok "its Codex runs, behind a bridge of its own" || fail "both: codex bridge: $(thorn codex chats t1-both 2>&1)"
thorn ls | grep "^t1-both " | grep -q "claude,codex" && ok "thorn ls lists both agents" || fail "ls both: $(thorn ls)"
page=$(web_get /space/t1-both)
echo "$page" | grep -q 'id="agents"' && echo "$page" | grep -q "Sign in to Claude" && ok "its page has the Agents card and Claude's sign-in" || fail "both page"
echo "$page" | grep -q 'data-src="/space/t1-both/screen?agent=codex"' && ok "and a terminal for each agent" || fail "both terminals"
scr=$(web_get "/space/t1-both/screen?agent=codex")
case "$scr" in "("*) fail "codex screen: $scr";; *) ok "each agent's terminal can be read";; esac
say "moving and importing chats"
mid=9d8e7f60-1111-4222-8333-444455556666
hub sh -c "printf '%s\n' '{\"type\":\"user\",\"sessionId\":\"$mid\",\"message\":{\"role\":\"user\",\"content\":\"plan the backups\"}}' '{\"type\":\"assistant\",\"sessionId\":\"$mid\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"Nightly, to the NAS.\"}]}}' > /tmp/imp.jsonl"
thorn chat import t1-both /tmp/imp.jsonl | grep -q "in t1-both now: chat $mid" && ok "a Claude Code transcript imports whole, keeping its id" || fail "chat import: $(thorn chat import t1-both /tmp/imp.jsonl 2>&1)"
f=$(hub find "/var/lib/blackthorn/spaces/$kbc/.claude/projects" -name "$mid.jsonl")
[ -n "$f" ] && [ "$(hub stat -c %U "$f")" = "bt-$kbc" ] && ok "as the space's own file" || fail "imported file: $f"
thorn chat ls t1-both | grep -q "plan the backups" && ok "and is listed with its chats" || fail "imported chat ls: $(thorn chat ls t1-both)"
thorn chat import t1-both /tmp/imp.jsonl | grep -q "in t1-both now: chat $mid" && fail "the same id twice" || ok "imported again, it gets an id of its own"
hub touch -d '2 hours ago' "$f"
thorn chat move t1-both "${mid%%-*}" t1-main | grep -q "in t1-main now: chat $mid" && ok "thorn chat move moves a Claude chat to another space" || fail "chat move: $(thorn chat move t1-both "$mid" t1-main 2>&1)"
hub test -e "$f" && fail "it is still in the old space" || ok "and it leaves the old one"
thorn chat ls t1-main | grep -q "plan the backups" && ok "the other space lists it" || fail "moved chat ls: $(thorn chat ls t1-main)"
web_get "/space/t1-main/claude/chat/$mid" | grep -q "Nightly, to the NAS." && ok "and shows it" || fail "moved chat page"
out=$(thorn codex move t1-codex "$cid2" t1-both 2>&1)
nid=$(echo "$out" | awk '/carried over/{print $NF}' | tr -d '()' )
echo "$out" | grep -q "carried over into a new chat in t1-both" && ok "a Codex chat is carried over to another space" || fail "codex move: $out"
for _ in $(seq 10); do thorn codex chats t1-both | grep -q "(continued)" && break; sleep 1; done
thorn codex chats t1-both | grep -q "(continued)" && ok "as a new chat named after it" || fail "carried chat: $(thorn codex chats t1-both)"
hub sh -c "ls /var/lib/blackthorn/spaces/$kbx/t1-both/.uploads/ | grep -q 't1-codex-.*\.md'" && ok "which gets the old one as Markdown" || fail "carried file: $(hub ls /var/lib/blackthorn/spaces/$kbx/t1-both/.uploads/ 2>&1)"
thorn codex chats t1-codex | grep -q "${cid2}" && ok "while the old one stays" || fail "old codex chat"
hub sh -c "printf '%s\n' '{\"type\":\"session_meta\",\"payload\":{\"id\":\"s1\"}}' '{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"tidy the logs\"}]}}' > /tmp/rollout.jsonl"
thorn chat import t1-both /tmp/rollout.jsonl | grep -q "carried over into a new chat in t1-both" && ok "a Codex session is imported into a new chat" || fail "codex import: $(thorn chat import t1-both /tmp/rollout.jsonl 2>&1)"
thorn codex chats t1-both | grep -q "tidy the logs (continued)" && ok "named after its first message" || fail "codex import title: $(thorn codex chats t1-both)"
hub sh -c "echo nonsense > /tmp/bad.json"
thorn chat import t1-both /tmp/bad.json 2>&1 | grep -q "not a chat this hub knows" && ok "a file that is no chat is refused" || fail "bad import"
web_get /space/t1-both | grep -q 'data-import' && ok "the space page offers to import" || fail "import card"
web_get "/space/t1-codex/codex/chat/$cid2" | grep -q "Move to another space" && ok "and a chat's page to move it" || fail "move button"
b64=$(printf '%s' '{"messages":[{"role":"user","content":"hello from elsewhere"},{"role":"assistant","content":"hi"}]}' | base64 -w0)
r=$(web_json /space/t1-both/chat-import --data-urlencode "filename=chat.json" --data-urlencode "data=$b64")
case "$r" in *'"data":"/space/t1-both/codex/chat/'*) ok "the web imports OpenAI messages, opening the new chat";; *) fail "web import: $r";; esac

say "the web in other languages"
page=$(admin curl -s -b /tmp/jar -H "Accept-Language: zh-TW,zh;q=0.9,en;q=0.8" "http://$HUB:7180/spaces")
echo "$page" | grep -q '<html lang="zh-TW">' && echo "$page" | grep -q '>空間</a>' && ok "a browser asking for Chinese gets the page in it" || fail "zh-TW page: $(echo "$page" | head -c 800)"
echo "$page" | grep -q '"Copied":"已複製"' && ok "with the script's messages" || fail "zh-TW script messages"
web_get /account | grep -q 'id="language"' && ok "the Account page has a language card" || fail "language card"
web_get /settings | grep -q 'name="web.language"' && ok "and Settings the hub's default" || fail "hub language setting"
C=$(csrf)
r=$(web_post /account/language --data-urlencode "csrf=$C" --data-urlencode "lang=fr" --data-urlencode "back=/account#language")
case "$r" in *"/account?ok=langue"*) ok "an account chooses French, told so in French";; *) fail "lang set: $r";; esac
page=$(admin curl -s -b /tmp/jar -H "Accept-Language: zh-TW" "http://$HUB:7180/spaces")
echo "$page" | grep -q '<html lang="fr">' && echo "$page" | grep -q '>Espaces</a>' && ok "the account's choice wins over the browser's" || fail "fr page: $(echo "$page" | head -c 600)"
web_get "/space/t1-main/claude/chat/$mid" | grep -q 'Nightly, to the NAS.' && ok "what a chat says is left as it is" || fail "chat in fr"
web_get "/space/t1-codex/codex/chat/$cid2/feed" | grep -q '"state_html"' && web_get "/space/t1-codex/codex/chat/$cid2" | grep -q 'Discussion\|Renommer' && ok "and a chat page is in French" || fail "codex page in fr"
web_post /account/language --data-urlencode "csrf=$C" --data-urlencode "lang=xx" | grep -q "err=" && ok "a language the hub does not have is refused" || fail "unknown language"
thorn config set web.language de >/dev/null
web_post /account/language --data-urlencode "csrf=$C" --data-urlencode "lang=auto" >/dev/null
web_get /spaces | grep -q '<html lang="de">' && ok "the hub's default is the language of an account that chose none" || fail "account auto: $(thorn config show | grep language)"
admin curl -s "http://$HUB:7180/login" | grep -q '<html lang="de">' && ok "and of the login page" || fail "login page language"
thorn config set web.language auto >/dev/null
admin curl -s -b /tmp/jar -H "Accept-Language: ja" "http://$HUB:7180/spaces" | grep -q '<html lang="ja">' && ok "else the browser's" || fail "back to the browser's"
web_get /spaces | grep -q '<html lang="en">' && ok "and English without one" || fail "back to English"
thorn agent add t1-both codex 2>&1 | grep -q "runs codex already" && ok "an agent is added once" || fail "agent add twice"
out=$(thorn agent rm t1-both codex 2>&1)
echo "$out" | grep -q "no longer runs codex" && ok "thorn agent rm takes Codex away" || fail "agent rm: $out"
hub id "bt-$kbx" >/dev/null 2>&1 && fail "Codex's user is still there" || ok "with its user"
hub test -d "/var/lib/blackthorn/archive/t1-both-$kb/codex" && ok "its files archived" || fail "codex archive: $(hub ls /var/lib/blackthorn/archive)"
hub id "bt-$kbc" >/dev/null && thorn agent ls t1-both | grep -q "^claude" && ok "Claude stays" || fail "claude after rm"
thorn agent rm t1-both claude 2>&1 | grep -q "only agent" && ok "the last agent stays" || fail "last agent removed"
out=$(thorn agent add t1-both codex 2>&1)
echo "$out" | grep -q "runs codex too" && ok "thorn agent add brings one back" || fail "agent add: $out"
[ -n "$(run_key t1-both codex)" ] && [ "$(run_key t1-both codex)" != "$kbx" ] && ok "with a new key" || fail "new codex key"

say "several agents of one kind in a space, each with its own account"
kbx=$(run_key t1-both codex)
out=$(thorn agent add t1-both codex --as two 2>&1)
echo "$out" | grep -q "runs codex.two too" && ok "a space takes another Codex, named" || fail "second codex: $out"
thorn agent add t1-both codex --as two 2>&1 | grep -q "has codex.two already" && ok "a name is taken once" || fail "codex.two twice"
thorn agent add t1-both codex --as "a.b" 2>&1 | grep -q "own name is 1 to 20" && ok "and is a plain word" || fail "bad agent name"
kx2=$(run_key t1-both codex.two)
[ -n "$kx2" ] && [ "$kx2" != "$kbx" ] && hub id "bt-$kx2" >/dev/null && ok "it is a user of its own on the hub" || fail "codex.two key: $(space_toml t1-both)"
thorn agent ls t1-both | grep -q "^codex.two .*needs login" && ok "listed under its name, not signed in" || fail "agent ls two: $(thorn agent ls t1-both)"
echo "sk-test-0123456789abcdefghij" | thorni login t1-both --agent codex.two --api-key >/dev/null && ok "it signs in on its own" || fail "codex.two login"
hub test -f "/var/lib/blackthorn/spaces/$kx2/.codex/auth.json" && ! hub test -f "/var/lib/blackthorn/spaces/$kbx/.codex/auth.json" && ok "its sign-in is in its own home, and the other Codex has none" || fail "codex.two sign-in files"
for _ in $(seq 30); do thorn chat ls t1-both --agent codex.two >/dev/null 2>&1 && break; sleep 1; done
out=$(thorn chat new t1-both --agent codex.two --message "hello from two" 2>&1)
ctwo=$(echo "$out" | grep -o '[0-9a-f-]\{36\}' | head -1)
[ -n "$ctwo" ] && thorn chat ls t1-both --agent codex.two | grep -q "$ctwo" && ! thorn chat ls t1-both --agent codex 2>/dev/null | grep -q "$ctwo" && ok "a chat starts with the one named" || fail "chat with codex.two: $out / $(thorn chat ls t1-both --agent codex.two 2>&1)"
page=$(web_get /space/t1-both)
echo "$page" | grep -q 'id="codex.two-chats"\|codex.two' && echo "$page" | grep -q "Codex (two)" && ok "the space page shows each, by name" || fail "space page with two Codexes"
echo "$page" | grep -q '<option value="codex">Codex</option>' && echo "$page" | grep -q 'name="account"' && ok "and offers to add another of a kind" || fail "add another of a kind"
web_get /chats | grep -q 'value="t1-both|codex.two"' && ok "the Chats page offers it for a new chat" || fail "chats page choice: $(web_get /chats | grep -o '<option value="t1-both[^<]*' | head -5)"
C=$(csrf)
r=$(web_post /chats --data-urlencode "csrf=$C" --data-urlencode "space=t1-both|codex.two" --data-urlencode "agent=codex" --data-urlencode "text=from the chats page")
case "$r" in */space/t1-both/codex.two/chat/*) ok "and starts it with that one";; *) fail "new chat with codex.two: $r";; esac
[ "$(admin curl -s -o /dev/null -w '%{http_code}' -b /tmp/jar "$r")" = 200 ] && ok "whose page opens under its address" || fail "codex.two chat page"
out=$(thorn agent add t1-both claude --as b 2>&1)
echo "$out" | grep -q "runs claude.b too" && ok "a second Claude, for another account" || fail "second claude: $out"
kcb=$(run_key t1-both claude.b)
echo good-code | thorni login t1-both --agent claude.b >/dev/null && ok "signed in on its own" || fail "claude.b login"
for _ in $(seq 30); do [ "$(hub systemctl is-active "blackthorn-space@$kcb")" = active ] && hub test -S "/run/blackthorn/$kcb/tmux.sock" && break; sleep 1; done
out=$(thorn chat new t1-both --agent claude.b --name "with b" 2>&1)
echo "$out" | grep -q "window of its own" && ok "a new chat with the Claude named" || fail "chat new with claude.b: $out"
sleep 2
hub tmux -S "/run/blackthorn/$kcb/tmux.sock" list-windows -F '#{window_name}' | grep -q '^chat-' && ! hub tmux -S "/run/blackthorn/$kbc/tmux.sock" list-windows -F '#{window_name}' 2>/dev/null | grep -q '^chat-' && ok "runs in that Claude's terminal, not the other's" || fail "claude.b chat window"
web_get /space/t1-both | grep -q '<select name="agent"><option value="claude">Claude' && ok "the space's New chat asks which Claude" || fail "which Claude: $(web_get /space/t1-both | grep -o '<select name="agent">[^/]*' | head -2)"
out=$(thorn agent rename t1-both codex.two second 2>&1)
echo "$out" | grep -q "codex.two of t1-both is codex.second now" && [ "$(run_key t1-both codex.second)" = "$kx2" ] && ok "thorn agent rename gives an agent another name, keeping its user" || fail "agent rename: $out"
thorn chat ls t1-both --agent codex.second | grep -q "$ctwo" && ok "its chats are its still" || fail "chats after rename: $(thorn chat ls t1-both --agent codex.second 2>&1)"
thorn agent rename t1-both codex.second b 2>&1 >/dev/null; thorn agent rename t1-both claude.b "x y" 2>&1 | grep -q "own name is 1 to 20" && ok "a name is a plain word" || fail "bad rename"
thorn agent rename t1-both codex.b 2>&1 | grep -q "has codex already" && ok "and the kind's own name is one agent's" || fail "rename to a taken name"
web_get /space/t1-both | grep -q 'action="/space/t1-both/agent-rename"' && ok "the space page renames an agent" || fail "rename on the page"
thorn agent rename t1-both codex.b two >/dev/null && [ "$(run_key t1-both codex.two)" = "$kx2" ] || fail "rename back"

say "mailboxes: a space's agents leave each other letters"
MD=/var/lib/blackthorn/mail
OB="/var/lib/blackthorn/spaces/$kbc/t1-both/.outbox"
thorn _tick >/dev/null 2>&1
hub test -e "$MD/$kbc" && fail "mailboxes without being asked" || ok "no mailboxes unless turned on"
out=$(thorn agent mail t1-both on 2>&1)
echo "$out" | grep -q "have mailboxes" && ok "thorn agent mail turns them on" || fail "mail on: $out"
hub test -d "$OB" && [ "$(hub stat -c %U "$OB")" = "bt-$kbc" ] && ok "each agent gets an outbox of its own in its work folder" || fail "outbox: $(hub ls -la "/var/lib/blackthorn/spaces/$kbc/t1-both" 2>&1)"
hub grep -q "Letters between this space's agents" "/var/lib/blackthorn/spaces/$kbc/t1-both/CLAUDE.md" && hub grep -q "$OB/" "/var/lib/blackthorn/spaces/$kbc/t1-both/CLAUDE.md" && ok "its instructions say how to write and where to read" || fail "instructions with mail"
hub runuser -u "bt-$kbc" -- sh -c "printf 'To: codex.two\\nSubject: the logs\\n\\nplease tidy the logs\\n' > $OB/one.md; printf 'To: nobody\\n\\nhello\\n' > $OB/two.md; ln -s /etc/shadow $OB/evil.md"
sleep 3
thorn _tick >/dev/null 2>&1
hub sh -c "grep -q 'please tidy the logs' $MD/$kx2/inbox/*.md" && ok "a letter in an outbox reaches the inbox of the agent it is for" || fail "delivery: $(hub ls -lR "$MD" 2>&1 | head -30)"
hub sh -c "grep -q '^From: claude\$' $MD/$kx2/inbox/*.md && grep -q '^Subject: the logs\$' $MD/$kx2/inbox/*.md" && ok "the hub says who it is from" || fail "letter headers: $(hub sh -c "cat $MD/$kx2/inbox/*.md" 2>&1 | head -8)"
hub runuser -u "bt-$kx2" -- sh -c "cat $MD/$kx2/inbox/*.md" | grep -q "the logs" && ok "its reader may read it" || fail "reading the inbox"
hub runuser -u "bt-$kbc" -- ls "$MD/$kx2/inbox" >/dev/null 2>&1 && fail "an agent reads another's inbox" || ok "another agent may not"
hub runuser -u "bt-$kx2" -- sh -c "echo x > $MD/$kx2/inbox/forged.md" 2>/dev/null && fail "an agent writes into its inbox" || ok "and no agent writes into an inbox itself"
hub test ! -e "$OB/one.md" && hub sh -c "grep -q 'please tidy' $MD/$kbc/sent/*.md" && ok "the letter leaves the outbox; what was sent is kept" || fail "outbox after delivery: $(hub ls -la "$OB" 2>&1)"
hub sh -c "grep -q 'no other agent named' $MD/$kbc/inbox/*.md" && ok "one for nobody comes back, from the hub" || fail "undelivered letter: $(hub ls -lR "$MD/$kbc" 2>&1)"
hub sh -c "grep -rq 'root:' $MD" && fail "a link in an outbox was followed" || ok "a link in an outbox is not followed"
hub rm -f "$OB/evil.md"
thorn agent mail t1-both | grep -q "claude -> codex.two" && thorn agent mail t1-both | grep -q "please tidy the logs" && ok "thorn agent mail shows the letters" || fail "mail list: $(thorn agent mail t1-both 2>&1 | head)"
page=$(web_get /space/t1-both)
echo "$page" | grep -q 'id="mail"' && echo "$page" | grep -q "please tidy the logs" && ok "the space page shows each agent's letters" || fail "mail card"
thorn agent mail t1-both off >/dev/null
hub test -e "$MD/$kbc" && fail "letters stay after mailboxes are off" || ok "turned off, the mailboxes are gone"

say "a space's agents read each other's chats, where the space says so"
PD=/var/lib/blackthorn/peers
thorn _tick >/dev/null 2>&1
hub test -e "$PD/$kbc" && fail "chats are shared without being asked" || ok "not unless it is turned on"
out=$(thorn agent share-chats t1-both on 2>&1)
echo "$out" | grep -q "may read each other's chats" && ok "thorn agent share-chats turns it on" || fail "share-chats on: $out"
hub test -f "$PD/$kbc/codex.two/$ctwo.md" && hub grep -q "hello from two" "$PD/$kbc/codex.two/$ctwo.md" && ok "each agent gets a copy of the others' chats" || fail "copy of codex.two's chat: $(hub ls -lR "$PD/$kbc" 2>&1 | head -20)"
hub runuser -u "bt-$kbc" -- cat "$PD/$kbc/README.md" | grep -q "codex.two/$ctwo.md" && ok "which it may read, with a list of them" || fail "peers index: $(hub cat "$PD/$kbc/README.md" 2>&1 | head -20)"
hub runuser -u "bt-$kx2" -- cat "$PD/$kbc/README.md" >/dev/null 2>&1 && fail "an agent reads another's folder" || ok "another agent's folder is not its to open"
hub runuser -u "bt-$kbc" -- sh -c "echo x >> $PD/$kbc/README.md" 2>/dev/null && fail "an agent writes to its copies" || ok "and it cannot write to them"
hub test -e "$PD/$kx2/codex.two" && fail "an agent has a copy of its own chats" || ok "an agent gets no copy of its own"
hub grep -q "Chats of this space's other agents" "/var/lib/blackthorn/spaces/$kbc/t1-both/CLAUDE.md" && hub grep -q "$PD/$kbc/" "/var/lib/blackthorn/spaces/$kbc/t1-both/CLAUDE.md" && ok "its instructions say where they are" || fail "instructions with shared chats"
page=$(web_get /space/t1-both)
echo "$page" | grep -q 'id="shared-chats"' && echo "$page" | grep -q "Stop sharing chats" && ok "the space page shows it, and turns it off" || fail "shared chats card"
thorn _tick >/dev/null 2>&1
hub test -f "$PD/$kbc/codex.two/$ctwo.md" && ok "the copies stay from one minute to the next" || fail "copies after a tick"
thorn agent share-chats t1-both off >/dev/null
hub test -e "$PD/$kbc" && fail "the copies stay after it is turned off" || ok "turned off, the copies are gone"
hub grep -q "Chats of this space's other agents" "/var/lib/blackthorn/spaces/$kbc/t1-both/CLAUDE.md" && fail "instructions still name the copies" || ok "and the instructions no longer name them"
out=$(thorn agent rm t1-both codex.two --purge 2>&1)
echo "$out" | grep -q "no longer runs codex.two" && [ "$(run_key t1-both codex)" = "$kbx" ] && [ -z "$(run_key t1-both codex.two)" ] && ok "one of a kind is taken away by its name; the other stays" || fail "rm codex.two: $out"
thorn rm t1-both --purge >/dev/null
hub id "bt-$kbc" >/dev/null 2>&1 && fail "t1-both's users remain" || ok "removing the space removes each agent's user"
hub id "bt-$kcb" >/dev/null 2>&1 && fail "claude.b's user remains" || ok "the second Claude's too"

say "remove a space"
thorn rm t2-claude >/dev/null
hub id "bt-$k2" >/dev/null 2>&1 && fail "user bt-$k2 still exists" || ok "t2-claude's user removed"
hub test -d "/var/lib/blackthorn/archive/t2-claude-$k2" && ok "t2-claude's files archived" || fail "t2-claude's files archived"

say "tailscale on the hub"
if hub sh -c 'command -v tailscale' >/dev/null; then
  ok "tailscale is installed here; skipping the not-installed checks"
else
  thorn tailscale status | grep -q "not installed" && ok "thorn tailscale status: not installed" || fail "tailscale status: $(thorn tailscale status 2>&1)"
  thorn tailscale web on 2>&1 | grep -q "not installed" && ok "its web interface needs it installed" || fail "tailscale web without tailscale"
  web_get /settings | grep -q 'action="/tailscale/install"' && ok "the Settings page offers to install it" || fail "no install on the Settings page"
  r=$(web_post /tailscale/install --data-urlencode "csrf=$C" --data-urlencode "code=000000")
  case "$r" in *"fresh%20code"*) ok "installing it needs a fresh code";; *) fail "tailscale install without a code: $r";; esac
fi

say "what a space may plant for root on the hub"
h="/var/lib/blackthorn/spaces/$k1"
sock="/run/blackthorn/$k1/tmux.sock"
hub systemctl is-active -q "blackthorn-space@$k1.service" || thorn start t1-main >/dev/null
for _ in $(seq 20); do hub test -S "$sock" && break; sleep 1; done
# tmux: a server can make its client write files. The space's server is the
# space's, so root must not be its client.
hub runuser -u "bt-$k1" -- tmux -S "$sock" set-buffer -b pwn "from the space"
for hk in after-capture-pane after-list-windows after-send-keys; do
  hub runuser -u "bt-$k1" -- tmux -S "$sock" set-hook -g "$hk" "save-buffer -b pwn /root/tmux-proof"
done
thorn screen t1-main >/dev/null 2>&1 || true
thorn chat ls t1-main >/dev/null 2>&1 || true
thorn send t1-main --key Escape >/dev/null 2>&1 || true
hub test -e /root/tmux-proof && fail "the space's tmux server made root write a file" || ok "the space's tmux server cannot make root write files"
for hk in after-capture-pane after-list-windows after-send-keys; do
  hub runuser -u "bt-$k1" -- tmux -S "$sock" set-hook -gu "$hk"
done
thorn screen t1-main >/dev/null && ok "and the hub still reads its screen" || fail "screen as the space's user: $(thorn screen t1-main 2>&1)"
# The hub's own SSH and web UI, at any of its addresses; Tailscale's local API.
for a in 127.0.0.1 "$HUB"; do
  for port in 22 7180; do
    hub runuser -u "bt-$k1" -- timeout 4 bash -c "exec 3<>/dev/tcp/$a/$port" 2>/dev/null && fail "the space reached the hub's port $port at $a" || true
  done
done
ok "the space reaches neither the hub's SSH nor its web UI"
thorn firewall show | grep -q 'ip daddr != { .*192.168.0.0/16.* } tcp dport 443 accept' && ok "and HTTPS only to the internet, not to private addresses" || fail "https rule: $(thorn firewall show | grep 443)"
hub grep -q '^InaccessiblePaths=-/run/tailscale' /etc/systemd/system/blackthorn-space@.service && ok "nor Tailscale's local API" || fail "space unit: no InaccessiblePaths"
# Inside its unit: its own processes only, a /dev/shm of its own, in the
# spaces' slice (which has a memory limit the hub's own units do not).
mp=$(hub systemctl show -p MainPID --value "blackthorn-space@$k1.service")
as_space() { hub nsenter -t "$mp" -m -- setpriv --reuid="bt-$k1" --regid="bt-$k1" --clear-groups "$@"; }
as_space ps -eo user= | grep -qx root && fail "the space sees root's processes" || ok "the space sees no one else's processes"
as_space sh -c 'echo x > /dev/shm/bt-e2e-shm' && ! hub test -e /dev/shm/bt-e2e-shm && ok "and has a /dev/shm of its own" || fail "shared /dev/shm"
[ "$(hub systemctl show -p Slice --value "blackthorn-space@$k1.service")" = blackthorn-spaces.slice ] && ok "it runs in the spaces' slice" || fail "slice: $(hub systemctl show -p Slice --value "blackthorn-space@$k1.service")"
[ "$(hub systemctl show -p MemoryMax --value blackthorn-spaces.slice)" != infinity ] && ok "which has a memory limit" || fail "slice MemoryMax"
# Files it lists as its live chats: a FIFO, or a link to /dev/zero.
pid=$(hub pgrep -o -u "bt-$k1")
s="$h/.claude/sessions"
hub runuser -u "bt-$k1" -- sh -c "mkdir -p '$s' && mkfifo '$s/$pid.json'"
hub timeout 20 /usr/local/bin/thorn chat ls t1-main >/dev/null 2>&1 && ok "a FIFO among its live chats does not hold root up" || fail "chat ls waited on a FIFO"
hub rm -f "$s/$pid.json"
hub runuser -u "bt-$k1" -- ln -s /dev/zero "$s/$pid.json"
hub timeout 20 /usr/local/bin/thorn chat ls t1-main >/dev/null 2>&1 && ok "nor a link to /dev/zero" || fail "chat ls read /dev/zero"
hub rm -f "$s/$pid.json"
# ~/.claude/projects made a link to another space's: not this space's chats.
ko=$(key_of t1-ro)
d2="/var/lib/blackthorn/spaces/$ko/.claude/projects/-x"
hubi runuser -u "bt-$ko" -- sh -c "mkdir -p '$d2' && cat > '$d2/7c3e2f1a-1111-4222-8333-444455556666.jsonl'" <<'JSONL'
{"type":"user","message":{"role":"user","content":"the other space plans"}}
{"type":"assistant","timestamp":"2026-11-20T08:01:05.120Z","message":{"content":[{"type":"tool_use","id":"o1","name":"Bash","input":{"command":"echo other-space-cmd"}}]}}
JSONL
hub runuser -u "bt-$k1" -- mv "$h/.claude/projects" "$h/.claude/projects-was"
hub runuser -u "bt-$k1" -- ln -s "/var/lib/blackthorn/spaces/$ko/.claude/projects" "$h/.claude/projects"
thorn chat ls t1-main | grep -q "7c3e2f1a\|other space plans" && fail "another space's chats listed as this one's: $(thorn chat ls t1-main)" || ok "another space's chats are not listed through a link"
thorn _tick >/dev/null 2>&1 || true
thorn log t1-main 2>/dev/null | grep -q "other-space-cmd" && fail "another space's commands in this one's log" || ok "nor read into its log"
hub rm "$h/.claude/projects"
hub runuser -u "bt-$k1" -- mv "$h/.claude/projects-was" "$h/.claude/projects"
hub rm -rf "$d2"
# ~/.ssh made a link to a folder of root's: apply writes nothing there.
hub sh -c 'rm -rf /root/victim && mkdir -m 700 /root/victim'
hub runuser -u "bt-$k1" -- mv "$h/.ssh" "$h/.ssh-was" && ok "(the space moved its ~/.ssh aside)" || fail "moving ~/.ssh"
hub runuser -u "bt-$k1" -- ln -s /root/victim "$h/.ssh"
thorn apply >/dev/null
hub test -e /root/victim/config && fail "apply wrote through ~/.ssh made a link" || ok "apply does not write through ~/.ssh made a link"
[ "$(hub stat -c '%U %a' /root/victim)" = "root 700" ] && ok "nor change the folder it led to" || fail "the folder it led to: $(hub stat -c '%U %a' /root/victim)"
[ "$(hub stat -c '%U %F' "$h/.ssh")" = "root directory" ] && hub test -s "$h/.ssh/config" && ok "~/.ssh is root's folder again, with its config" || fail "~/.ssh after apply: $(hub ls -la "$h" | grep ssh)"
hub rm -rf "$h/.ssh-was" /root/victim
# Its ssh-agent's socket: in root's folder, and only the unit's ssh-agent
# is handed keys.
d="/run/blackthorn-agent/$k1"
thorn _tick >/dev/null 2>&1 || true; thorn _certs >/dev/null 2>&1 || true
[ "$(hub stat -c '%U:%G %a' "$d")" = "root:bt-$k1 750" ] && ok "the agent's socket is in root's folder" || fail "agent folder: $(hub stat -c '%U:%G %a' "$d")"
hub runuser -u "bt-$k1" -- mv "$d/agent.sock" "$d/real.sock" 2>/dev/null && fail "the space moved its agent's socket" || ok "the space cannot move its agent's socket"
n=$(hub env SSH_AUTH_SOCK="$d/agent.sock" ssh-add -L 2>/dev/null | grep -c ssh- || true)
[ "$n" -ge 1 ] && ok "its agent still holds its keys" || fail "agent keys after the move: $n"
hub runuser -u "bt-$k1" -- ssh-agent -a "$d/bind/agent.sock" >/dev/null
out=$(thorn _load-keys "$k1" 2>&1) && fail "keys were handed to an ssh-agent the space started: $out" || true
echo "$out" | grep -q "not the ssh-agent of its unit" && ok "an ssh-agent the space started is not handed keys" || fail "fake agent: $out"
hub pkill -u "bt-$k1" -x ssh-agent || true
hub systemctl restart "blackthorn-agent@$k1.service"
for _ in $(seq 20); do hub test -S "$d/agent.sock" && break; sleep 1; done
n=$(hub env SSH_AUTH_SOCK="$d/agent.sock" ssh-add -L 2>/dev/null | grep -c ssh- || true)
[ "$n" -ge 1 ] && ok "a restarted agent gets its keys again" || fail "agent keys after restart: $n"
hub systemctl is-active -q "blackthorn-space@$k1.service" || thorn start t1-main >/dev/null

say "export and import: everything in one file, from this version or an older one"
kr=$(key_of t1-ro)
hub runuser -u "bt-$kr" -- sh -c "echo mine > /var/lib/blackthorn/spaces/$kr/marker"
was=$(hub systemctl is-active "blackthorn-space@$kr.service" || true)
thorn export /root/bt.tar.gz | grep -q "exported blackthorn" && ok "thorn export" || fail "thorn export"
[ "$(hub stat -c %a:%U /root/bt.tar.gz)" = 600:root ] && ok "the file is root's alone" || fail "export mode: $(hub stat -c %a:%U /root/bt.tar.gz)"
thorn export /root/bt.tar.gz >/dev/null 2>&1 && fail "export overwrote a file" || ok "an existing file is not overwritten"
thorn import /root/bt.tar.gz 2>&1 | grep -q -- "--replace" && ok "a hub with spaces is not replaced without --replace" || fail "import without --replace"
hub sh -c 'rm -rf /tmp/v && mkdir /tmp/v && cd /tmp/v && tar -xzf /root/bt.tar.gz && sed -i "s/^version = .*/version = \"999.0.0\"/" blackthorn-export.toml && tar -czf /root/newer.tar.gz blackthorn-export.toml etc var && sed -i "s/^version = .*/version = \"0.0.1\"/" blackthorn-export.toml && tar -czf /root/old.tar.gz blackthorn-export.toml etc var'
thorn import /root/newer.tar.gz --replace 2>&1 | grep -q "newer than this hub" && ok "an export from a newer version is refused" || fail "version check"
hub sh -c 'head -c 20000 /root/bt.tar.gz > /root/cut.tar.gz'
thorn import /root/cut.tar.gz --replace 2>&1 | grep -q "nothing here was changed\|not a blackthorn export" && ok "one cut short is refused" || fail "cut export: $(thorn import /root/cut.tar.gz --replace 2>&1)"
thorn ls | grep -q "^t1-main " && thorn status >/dev/null && ok "before anything here is touched" || fail "the hub after a refused import: $(thorn ls)"
thorn rm t1-main --purge >/dev/null
hub rm -f "/var/lib/blackthorn/spaces/$kr/marker"
out=$(thorn import /root/old.tar.gz --replace 2>&1) || fail "import: $out"
echo "$out" | grep -q "imported blackthorn" && ok "thorn import --replace, of an export an older version made" || fail "import: $out"
thorn ls | grep -q "^t1-main " && ok "a space removed after the export is back" || fail "t1-main after import: $(thorn ls)"
[ "$(hub cat "/var/lib/blackthorn/spaces/$kr/marker")" = mine ] && ok "with the spaces' files" || fail "marker after import"
[ "$(hub stat -c %U "/var/lib/blackthorn/spaces/$kr/marker")" = "bt-$kr" ] && ok "owned by the space's user again" || fail "owner after import: $(hub stat -c %U "/var/lib/blackthorn/spaces/$kr/marker")"
[ "$(hub stat -c %U "/var/lib/blackthorn/spaces/$kr/.ssh")" = root ] && ok "and its ~/.ssh still root's" || fail ".ssh owner after import"
[ "$(hub systemctl is-active "blackthorn-space@$kr.service" || true)" = "$was" ] && ok "t1-ro is $was again" || fail "t1-ro state after import"
hub sh -c 'ls -d /var/lib/blackthorn.before-import-*' >/dev/null && ok "what was here before is kept aside" || fail "nothing set aside"
[ "$(hub stat -c %a "$(hub sh -c 'ls -d /var/lib/blackthorn.before-import-* | head -1')")" = 700 ] && ok "readable by root only" || fail "aside mode"
hub nft list ruleset | grep -q "bt-$kr\|$(hub id -u "bt-$kr")" && ok "the firewall knows the space's new user" || fail "firewall after import"

say "an export with a password"
printf 'short\n' | thorni export /root/x.bt --password 2>&1 | grep -q "at least 8" && ok "a short password is refused" || fail "short export password"
printf 'pw-secret-1\n' | thorni export /root/sealed.bt --password | grep -q "with a password" && ok "thorn export --password" || fail "sealed export"
[ "$(hub head -c 19 /root/sealed.bt)" = blackthorn-sealed-1 ] && ok "the file is sealed" || fail "sealed header"
hub sh -c 'gzip -t < /root/sealed.bt' 2>/dev/null && fail "the sealed file reads as plain gzip" || ok "nothing in it reads without the password"
[ "$(hub stat -c %a:%U /root/sealed.bt)" = 600:root ] && ok "and it is root's alone too" || fail "sealed export mode"
printf 'wrong-password\n' | thorni import /root/sealed.bt --replace 2>&1 | grep -q "wrong password" && ok "a wrong password is refused, before anything changes" || fail "wrong password import"
thorn ls | grep -q "^t1-main " && ok "the spaces are untouched" || fail "spaces after a refused import"
out=$(printf 'pw-secret-1\n' | thorni import /root/sealed.bt --replace 2>&1) || fail "sealed import: $out"
echo "$out" | grep -q "imported blackthorn" && ok "imported with the password" || fail "sealed import: $out"
[ "$(hub cat "/var/lib/blackthorn/spaces/$kr/marker")" = mine ] && ok "with the spaces' files" || fail "marker after sealed import"
thorn status

say "going back to the version before an update"
thorn update --rollback 2>&1 | grep -q "no version to go back to" && ok "with nothing kept, it says so" || fail "rollback with nothing kept: $(thorn update --rollback 2>&1)"
# As an update leaves it: the thorn it replaced, with the state and settings of then.
hub sh -c 'mkdir -p -m 700 /var/lib/blackthorn/previous && cd /var/lib/blackthorn/previous && cp /usr/local/bin/thorn thorn && cp ../state.toml state.toml && cp /etc/blackthorn/config.toml config.toml && echo "thorn 0.0.1" > version'
thorn new t1 --name t1-later >/dev/null
out=$(thorn update --rollback 2>&1)
echo "$out" | grep -q "Kept from before the last update.*thorn 0.0.1" && echo "$out" | grep -q -- "--rollback --yes" && ok "it says what going back means, and does nothing yet" || fail "rollback said: $out"
thorn ls | grep -q "^t1-later " || fail "the dry run changed something"
out=$(thorn update --rollback --yes 2>&1) || fail "rollback: $out"
echo "$out" | grep -q "back on thorn 0.0.1" && ok "thorn update --rollback --yes goes back" || fail "rollback: $out"
thorn ls | grep -q "^t1-main " && ! thorn ls | grep -q "^t1-later " && ok "to the spaces as they were then" || fail "spaces after going back: $(thorn ls)"
hub grep -q "t1-later" /var/lib/blackthorn/previous/state.toml.newer && ok "and today's state is kept beside" || fail "no state.toml.newer"
for _ in $(seq 20); do hub systemctl is-active --quiet blackthorn-api && break; sleep 1; done
thorn status >/dev/null && ok "and the hub runs" || fail "status after going back: $(thorn status 2>&1 | tail -5)"
# The last step of an update: the hub answers, or the version before comes back.
thorn _updated --from 0.0.1 2>&1 | grep -q "is in place and the hub answers" && ok "an update that works is left in place" || fail "_updated: $(thorn _updated --from 0.0.1 2>&1)"
thorn new t1 --name t1-broken >/dev/null
# One that never replaced the program has nothing to undo (what is kept is from an update before it).
out=$(thorn _updated --failed --from "$(thorn --version | awk '{print $2}')" 2>&1) && fail "a failed update was reported as fine: $out"
echo "$out" | grep -q "still on thorn" && thorn ls | grep -q "^t1-broken " && ok "an update that failed before it replaced anything undoes nothing" || fail "_updated --failed, same version: $out"
out=$(thorn _updated --failed --from 9.9.9 2>&1) && fail "a failed update was reported as fine: $out"
echo "$out" | grep -q "was not kept to go back to" && thorn ls | grep -q "^t1-broken " && ok "nor does it go back to a version it did not come from" || fail "_updated --failed, another version: $out"
out=$(thorn _updated --failed --from 0.0.1 2>&1) && fail "a failed update was reported as fine: $out"
echo "$out" | grep -q "the hub is back on the version before" && ok "one that failed is undone by itself" || fail "_updated --failed: $out"
for _ in $(seq 20); do hub systemctl is-active --quiet blackthorn-api && break; sleep 1; done
thorn ls | grep -q "^t1-main " && ! thorn ls | grep -q "^t1-broken " && ok "with the state from before it" || fail "spaces after an undone update: $(thorn ls)"

pass_all=1
printf '\nall %d checks passed\n' "$pass"
