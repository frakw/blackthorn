# <img src="assets/logo.svg" width="40" height="40" alt="" align="top"> blackthorn

blackthorn turns one small, isolated machine into the place where your AI
coding agents live. They keep running there, you reach them from your phone
or laptop, and each one can work on exactly one of your machines, over SSH,
one way only.

Status: **early (v0.19)**. It works and is tested end to end, but expect
changes. Read [THREAT_MODEL.md](THREAT_MODEL.md) before trusting it with
anything important.

## What it does

1. **Agents that keep running.** Each space runs Claude Code as a Remote
   Control server: open as many chats as you like from the Claude app or
   claude.ai/code. Spaces survive disconnects, restart after crashes and
   come back after a reboot.
2. **Many machines from one place.** Sign in to Claude on the hub only. The
   machines it works on need an SSH server and one line in
   `authorized_keys`. Linux, macOS and Windows.
3. **One-way isolation, simple permissions.** A space is *the machines you
   give it, and the agents that work on them* (Claude, Codex, or both, each
   a user of its own on the hub). It can reach those machines and nothing else; the
   machines cannot reach the hub at all. Cut a machine off from everything
   with one **block**. All of it is enforced by the kernel, not by asking
   the model. On the machines themselves, each space has **logins of its
   own**, set machine by machine: an ordinary user for its project, a
   read-only one, and root only for a time you choose, and only one space
   at a time on a machine.
4. **Keys stay on the hub.** Private keys never leave root-only files; each
   space gets only its own key, through an agent it cannot read. Keys only
   work from the hub's address.
5. **See everything.** A web UI with a live map of machines and spaces,
   or the same from the command line. Every command a space runs
   is recorded on the hub, and on machines set up for logins of each
   space's own, on the machine too, where only its root reads.

## How it works

```
 your phone / laptop ── Remote Control (via claude.ai) ──┐
 you ── web UI / SSH over your tailnet, 2FA ──┐          │
                                              ▼          ▼
 ┌──────────────────────── blackthorn hub ───────────────────────────┐
 │ thorn (root): state, keys, firewall, systemd units                │
 │ web UI: unprivileged process ── root API on a Unix socket         │
 │                                                                   │
 │ space "fig-claude"                                                │
 │   claude = Unix user bt-1a2b3c4d    ssh-agent: fig's key          │
 │   tmux ─ claude remote-control      nftables: may reach fig:22    │
 │ space "ops"                                                       │
 │   claude = Unix user bt-5e6f7a8b    ssh-agent: fig's read-only    │
 │   codex  = Unix user bt-9c0d1e2f      key, nas's user key (each)  │
 │   tmux ─ codex (chats on the web)   nftables: fig:22, nas:22      │
 └───────────────┬───────────────────────────────────────────────────┘
                 │ outbound SSH only
        ┌────────┴─────────┐
        ▼                  ▼
       fig                nas
       (machines cannot connect to the hub: the hub's firewall drops them)
```

Each agent of a space is:

- **its own Unix user** (`bt-<key>`), so spaces, and the agents of one
  space, cannot read each other's files, sign-ins, chats or ssh-agents
  (Codex never sees Claude's token, nor Claude OpenAI's);
- **a systemd unit** (`blackthorn-space@<key>`) running a tmux server whose
  only pane runs the agent, sandboxed with `ProtectSystem=strict`,
  `ProtectHome`, `NoNewPrivileges` and friends;
- **an ssh-agent** (`blackthorn-agent@<key>`) holding the keys of its
  machines, each for the login it has there now: a machine where it is
  read-only gets no key that logs in as more. Root loads the keys;
  ssh-agent refuses to let the space user read its memory;
- **nftables rules** matching the space's uid: it may send packets only to
  loopback (but not the hub's own SSH and web UI), your DNS servers, HTTPS
  to the internet (for Anthropic; not to your own networks), and the SSH
  port of the machines it may reach. Everything else is rejected, including packets
  on connections that were already open, so blocks and taking a machine
  from a space take effect at once.

The hub's own inbound firewall drops every connection from a managed
machine, and, if you list your devices, allows the admin ports (SSH, web UI)
from those only.

## Requirements

- A dedicated machine or VM running Debian 13 with systemd. Nothing else
  should run on it. (Other systemd distributions with nftables may work but
  are untested.)
- `tmux`, `openssh-client`, `nftables` (`thorn init` tells you what is
  missing). For SSH two-factor: `openssh-server`,
  `libpam-google-authenticator`.
- An account for each agent you use; a hub needs only those. For Claude
  spaces: a Claude plan with Remote Control (Pro, Max, Team or Enterprise).
  Each space signs in once; tokens from `claude setup-token` cannot be used,
  because they cannot start Remote Control.
- For Codex spaces: a ChatGPT plan with Codex (device code sign-in allowed
  for your account or workspace), or an OpenAI API key.
- For Antigravity spaces: a Google account, or a Gemini API key.
- For OpenCode spaces: an account or API key of a provider OpenCode works
  with (its own sign-in asks which). For Grok spaces: an xAI account, or an
  xAI API key.
- Machines to manage (Linux, macOS or Windows with OpenSSH Server),
  reachable from the hub at a fixed IP address. A Tailscale or Headscale
  tailnet works well. Logins of each space's own are for Linux machines;
  see [macOS and Windows machines](#macos-and-windows-machines).

## Install

On the hub (Debian 13 is what every release is tested on; the installer
also knows the package managers of Ubuntu, Fedora and Arch):

```sh
curl -fsSL https://blackthorn.frakw.work/install.sh | sh
```

That one line:

1. installs `tmux`, `openssh-client` and `nftables` if they are missing;
2. downloads `thorn` (a static binary) and checks it against the release's
   `SHA256SUMS`;
3. offers to install Tailscale when it is missing (with Tailscale's own
   installer; for Headscale it asks for your server's URL), so only your
   own devices can reach the hub;
4. runs `thorn init`: systemd units, the firewall, and the web UI, turned on;
5. lists your tailnet's devices and asks which may administer the hub (its
   SSH and web UI); managed machines are shown but can never be picked;
6. asks for your web account: a password, then a QR code for your
   authenticator app.

It ends by printing the web UI's address. Open it, log in, and do the rest
there: on Settings, install Claude Code, Codex and/or Antigravity (each with its maker's
installer, into a root-owned place, so spaces run it but cannot change it;
the same button updates it later); then add a machine, create a space on
it, and sign it in.

Run the same line again to upgrade, or press **Update** on the web UI's
Settings page when it says a new release is out (`sudo thorn update` does the
same); your configuration stays as it is. An update keeps the version it
replaces, checks at its end that the hub answers, and goes back by itself if
it does not; `sudo thorn update --rollback` says what going back by hand
means, and `--yes` does it. What each version changed is in
[CHANGELOG.md](CHANGELOG.md). Claude Code is updated from
Settings too (`sudo thorn agent install claude`). Other options: `--claude` (install
Claude Code at once), `--version v0.3.0`, `--no-web`, `--tailscale` /
`--no-tailscale`, `--login-server URL` (your Headscale), and `--binary ./thorn` to
install a binary you built yourself (`cargo build --release`; the hub needs
no compiler).

## Quick start

From the web UI, or the same from the command line:

```sh
# 0. Install Claude Code on the hub (or press Install on Settings).
sudo thorn agent install claude

# 1. Register a machine by IP. Confirm its host-key fingerprints when asked.
sudo thorn host add fig root@100.72.0.3

# 2. Put the printed line in fig's authorized_keys, then check:
sudo thorn host check fig

# 3. Create a space on it (Claude Code), sign it in once, and it starts.
sudo thorn new fig                 # creates "fig-claude"
sudo thorn login fig-claude

# 4. Open "fig-claude" in the Claude app or claude.ai/code and start chats.
sudo thorn status                  # the map, in text
```

A machine blackthorn reaches as root is then set up for logins of each
space's own by itself (see [Logins](#logins)). What a space may do there:

```sh
sudo thorn access fig-claude user        # its usual login: user or read-only
sudo thorn root fig-claude --for 8h      # root for a time (or --forever), then back
sudo thorn root fig-claude --off         # take it back now
```

Let `fig-claude` work on `nas` too (read-only there unless you say
otherwise; each machine has its own login and root), take it away again,
or cut a machine off for an hour:

```sh
sudo thorn connect fig-claude nas                 # --access user for more
sudo thorn root fig-claude --host nas --for 1h    # root on nas only
sudo thorn disconnect fig-claude nas
sudo thorn host block fig --for 1h --reason "kernel upgrade"
```

One space at a time has root on a machine: giving it to another takes it
from the first only when you say so (`--take`, or the checkbox on the
web). Spaces with a user login there cannot touch each other's files, so
root is the one way two spaces could change the same thing. Other chats of
the same space can still be at work on a machine at once: each space's
instructions tell its agent to look at what its own space ran there lately
(`sudo -n /usr/local/libexec/blackthorn-record --mine`) before changing
the machine itself. What other spaces ran is not theirs to see.

## Web UI

The web UI is the everyday way to run blackthorn, on a laptop or a phone:

- **Map**: the Claude app and the models your spaces use (framed as
  Anthropic's cloud, with your devices beside it), your tailnet and LAN
  (with the router, the hub's way to the internet), the device you manage
  the hub from, the hub (blackthorn and its spaces, framed as one machine), and
  the machines the spaces work on, as boxes and wires like a node editor.
  Arrows point the way commands go.
  Drag boxes around, pan and zoom; the layout is remembered in your browser.
- **Spaces**: each one's chats (new, continue, stop, delete; with
  Remote Control a new chat runs next to the others and shows in the Claude
  app), each with its own page to read and type into it (see
  [Chats on the web](#chats-on-the-web)),
  a live view of its terminal, Claude sign-in, its machines (the login and
  root on each, adding and removing them), and each agent's own app:
  the *Claude app* card (Claude's Remote Control on or off, the name the
  Claude app lists it by) and the *Codex app* card (Codex's Remote Control,
  pairing devices).
- **Machines**: the key line to install (with a Copy button), checking the
  machine's host keys, blocks, renaming.
- **Settings**: who may connect, never_manage and the web address, edited
  as lists of addresses with a picker that knows your tailnet's devices and
  whether they are online; Tailscale on the hub (install, sign in, its
  state, its own web interface); and the blackthorn version, with one-click
  updates.
- **On a phone's home screen**: the hub names itself, its icon and how it
  opens to the browser. *Add to Home Screen* (in Safari's Share menu, or
  Chrome's menu) puts it there, and it opens in a window of its own.
  Chrome installs a site as an app only over HTTPS (`thorn web https`).
- **Notifications** (on the Settings page): pushed to your phone through
  [ntfy](https://ntfy.sh) (ntfy.sh or your own server) when a managed
  machine tries to connect to the hub, a space fails or must sign in again,
  a chat's agent asks something and waits for your answer (over HTTPS the
  notice opens that chat), a block or root time ends, the hub's disk is getting full (under 10%
  free, and again under 3%), or a new release is out.
- **Account**: rename it, change your password, or move to a new
  authenticator app; see where it is logged in (browser, system, address,
  last used) and end any of those logins.
- **Language**: the pages come in English, 繁體中文, 简体中文, 日本語,
  한국어, Español, Français and Deutsch. Each account picks its own on its
  Account page (it follows it to every device and the apps); one that picks
  *Automatic* gets the hub's default (`web.language`, set on the Settings
  page; it is also the login page's), else its browser's language. Chats,
  terminals, code and what the agents write stay as they are.

The command line can do everything it can, for when it is down.

Logins need the password and a TOTP code; deleting or renaming anything,
removing a machine, adding one to a space, accepting new host keys and changing
settings ask for a fresh code again. The HTTP-facing process runs as an unprivileged, sandboxed user and
cannot act on its own: a root process behind a Unix socket checks every
login and code.

### HTTPS and passkeys

Passkeys (Face ID, Touch ID, Windows Hello, Android) and hardware keys with a
PIN log you in on their own, and stand in for the authenticator code where
one is asked again ("or use a passkey"). Add them on the **Account** page.
Browsers allow them only over HTTPS, under a name, so give the web UI one:

```sh
# Your own domain, e.g. a DNS record hub.example.com -> the hub's tailnet IP,
# and a certificate from certbot with a DNS challenge (the hub need not be
# reachable from the internet). Renew it as usual; blackthorn picks it up.
sudo thorn web https --cert /etc/letsencrypt/live/hub.example.com/fullchain.pem \
                     --key  /etc/letsencrypt/live/hub.example.com/privkey.pem --name hub.example.com

# Or Tailscale's own coordination server (not Headscale), with MagicDNS and
# HTTPS turned on in its admin console: a certificate for hub.<tailnet>.ts.net.
sudo thorn web https --tailscale

sudo thorn web https          # what is set
sudo thorn web https --off    # back to plain HTTP
```

Then it speaks only HTTPS. Without it, the password and code are enough.

It is plain HTTP until then. On install it listens on the hub's tailnet address when
Tailscale is up, where WireGuard already encrypts the traffic and no domain
or certificate is needed. Without Tailscale it listens on every address;
then narrow it down, and limit who may connect at all, on the
**Settings** page or from the command line:

```sh
sudo thorn config set web.listen 100.64.0.10:7180                 # the hub's tailnet address
sudo thorn config set inbound.admin_from "100.64.0.2, 100.64.0.3"  # your laptop and phone
sudo thorn config show
```

Settings changes are written to `/etc/blackthorn/config.toml` (its comments
stay) and applied at once. On the web they need a fresh code, and a change
that would shut out the device you are using is refused. Everything else in
the file is edited by hand, followed by `sudo thorn apply`.

Accounts are added and removed only on the hub itself, with
`sudo thorn web user add NAME` and `sudo thorn web user rm NAME`; once you
have written down the recovery codes, the terminal is cleared, so neither
they nor the QR code stay in its scrollback. Turn the web UI off with
`sudo thorn web disable`; the command line keeps working.

## SSH two-factor

```sh
sudo apt install openssh-server libpam-google-authenticator
sudo thorn harden ssh --totp       # key + authenticator code
sudo thorn harden ssh --fido       # or: a FIDO2 hardware key (ed25519-sk)
```

It shows a QR code, checks a code from your app, changes sshd, and **undoes
the change by itself after five minutes** unless you log in again from a
new terminal and run `sudo thorn harden confirm`. `sudo thorn harden undo`
restores the old settings at any time.

## Commands

| Command | What it does |
|---|---|
| `thorn init [--claude-from PATH] [--no-web]` | Set up the hub (the installer runs it); `--claude-from` copies a Claude Code binary in |
| `thorn claude status` / `install` | Claude Code on the hub: its version; install or update it (Anthropic's installer) |
| `thorn status [--json]` | The map: machines, the spaces on them, hub health |
| `thorn doctor [--report]` | Checks what the hub needs to work, each finding with what to do; `--report` adds what someone helping you needs to see |
| `thorn ls` | Spaces: machines, agents, logins, state, what they can reach |
| `thorn new HOST [--agent A[,B]] [--name N] [--access user\|read-only] [--root 8h\|forever\|no] [--single] [--local] [--arg A]...` | Create a space on a machine, with one agent or several (`--agent claude,codex`) |
| `thorn agent rename SPACE AGENT [NAME]` | Give an agent a name of its own (`claude` → `claude.work`), or take it away; its sign-in and chats stay |
| `thorn agent mail SPACE [on\|off]` | A space's mailboxes: its agents leave each other letters, which the hub delivers (off unless turned on). Without on or off: the letters |
| `thorn agent share-chats SPACE on\|off` | Whether a space's agents may read each other's chats (off unless turned on): read-only copies the hub keeps for each, secrets masked |
| `thorn agent ls SPACE` / `agent add SPACE AGENT [--as NAME]` / `agent rm SPACE AGENT [--purge]` | A space's agents: list, add one, take one away (its sign-in and chats are archived unless `--purge`). `--as`: another of a kind the space has, for another account (`claude --as work` is `claude.work`) |
| `thorn login SPACE [--agent A] [--api-key]` | Sign a space's agent in, then start it (Codex: a device code; Antigravity: a Google page and its code; OpenCode, Grok and other ACP agents: their own sign-in command, at this terminal; `--api-key`: an API key on standard input, for those that take one) |
| `thorn agent status [AGENT]` / `agent install AGENT` | The agents' programs on the hub (`claude`, `codex`, `antigravity`, `opencode`, `grok`): each one's version; install or update one from its maker |
| `thorn codex models SPACE` / `thorn antigravity models SPACE` | The models and efforts the space's agent offers |
| `thorn codex remote SPACE [on\|off]` / `pair` / `devices` / `unpair SPACE DEVICE` | The Codex app's Remote Control of a space: on or off, a pairing code, the devices paired |
| `thorn antigravity allow SPACE [ask\|ssh\|all]` | Which of its permission requests the hub allows by itself |
| `thorn antigravity remote SPACE [on\|off] [--name NAME]` | Remote Control for the Antigravity app, and its name there |
| `thorn start\|stop\|restart SPACE... \| --all [--agent A]` | Control spaces (each of their agents, or one) |
| `thorn connect SPACE HOST [--access read-only\|user]` / `thorn disconnect SPACE HOST` | Let a space work on one more machine (read-only by default); take one from it |
| `thorn access SPACE user\|read-only [--host H]` | A space's usual login on one of its machines; applies at once |
| `thorn root SPACE [--host H] [--take] [--for 8h \| --forever \| --ask \| --off]` | Give a space root on one of its machines for a time (at most 72h), until taken back, or on approval; take it back. One space at a time per machine (`--take` takes it over) |
| `thorn approvals [--all]` / `thorn approve ID` / `thorn deny ID [--reason R]` | Root commands spaces with root on approval asked for |
| `thorn log SPACE [-n 50]` | The commands a space ran (recorded by root) |
| `thorn attach SPACE [--agent A]` | Open the terminal of a space's agent |
| `thorn screen SPACE [--agent A]` / `thorn send SPACE [--agent A] TEXT` | Read or type into the terminal without attaching |
| `thorn rename OLD NEW [--rc-name N]` | Rename; same chats |
| `thorn share SPACE ACCOUNT view\|use\|manage\|none` / `thorn owner SPACE ACCOUNT` | Share a space; give it away |
| `thorn chat ls\|show\|new\|send\|stop\|rm SPACE ... [--agent A]` | A space's chats, whichever agent's (`--agent`: which, where a space has several; default Claude, else its only agent with chats on the hub): list (`--archived`), read, start (`--name`, `--message`), write (Codex, Antigravity, ACP agents: with `--file`, `--model`, `--effort`), stop, delete |
| `thorn chat answer\|resume\|unqueue\|rename\|archive\|unarchive SPACE ID ...` | For the chats of Codex, Antigravity and ACP agents: answer what the agent asks, send on or take back queued messages, name a chat, archive it and bring it back (Claude's: on the chat's page) |
| `thorn chat open SPACE ID` | Go back to an earlier Claude chat |
| `thorn chat export SPACE ID [-f md\|html\|json\|openai] [-o FILE]` | Export a chat to one file |
| `thorn chat move SPACE ID TO` / `thorn chat import SPACE FILE` | Move a chat to another space (whole, or carried over into a new chat); import one from a Claude Code, Codex or exported file |
| `thorn claude remote SPACE [on\|off]` | Claude's Remote Control (the Claude app, claude.ai/code): how it stands; on, or off: one local conversation, only from the hub (`thorn remote SPACE on\|off` does the same) |
| `thorn rm SPACE [--purge] [--purge-data]` | Delete; files are archived unless `--purge`; its folder on the machine stays unless `--purge-data` |
| `thorn host add NAME USER@IP [--port P]` | Register a machine and create its key |
| `thorn host ls` / `host check` / `host pubkey` / `host rescan` / `host rename` / `host rm` | Manage machines |
| `thorn host setup NAME [--print \| --verify]` | Set a Linux machine up for logins of each space's own, and log their commands there |
| `thorn host set-address NAME USER@IP [--port P]` | Move a machine to a new address (e.g. LAN to tailnet); its spaces stay |
| `thorn host block NAME [--for 30m] [--reason R]` / `host unblock` | Cut a machine off from every space |
| `thorn host drop-key NAME` | Once the machine takes blackthorn's certificates: check that one alone logs in, then remove blackthorn's key line from it |
| `thorn host limit NAME on\|off` | Whether blackthorn's key lines on a machine work only from the hub's addresses (on by default) |
| `thorn ca status` / `ca recovery [--replace]` / `ca rotate [--recovery-key FILE]` / `ca push --recovery-key FILE` | The hub's certificate authority for logins: how it stands, its recovery key, a new CA after a break-in |
| `thorn secret ls [SPACE]` / `secret set SPACE NAME [--url U] [--note N]` / `secret rm SPACE NAME` | Keys a space's work needs (an API key of a service), kept by the hub and put on its machines; the value is read from standard input |
| `thorn web enable\|disable` / `web user add [--admin]\|admin\|rm\|ls\|rename\|passwd\|totp-reset` | The web UI and its accounts |
| `thorn web https [--cert C --key K --name N \| --tailscale \| --off]` | HTTPS for the web UI (needed for passkeys) |
| `thorn web user passkey-rm NAME PASSKEY` | Remove a lost passkey |
| `thorn notify set [URL] [--token]` / `notify show\|test\|off` | Notifications to an ntfy topic (no URL: a new random topic on ntfy.sh) |
| `thorn config show` / `config set KEY VALUE` | The settings the web UI can change: admin devices, never_manage, web address, ... |
| `thorn harden ssh --totp\|--fido` / `harden confirm\|undo` | Two-factor SSH to the hub |
| `thorn firewall show [--planned]` / `firewall apply` | Inspect or reload the rules |
| `thorn apply` | Rewrite all generated files and reload everything |
| `thorn update [--check]` | Install the latest release (settings, accounts and spaces stay) |
| `thorn update --rollback [--yes]` | Go back to the version the last update replaced, with spaces, machines and settings as they were then |
| `thorn export FILE [--password]` / `thorn import FILE [--replace]` | Save everything to one file (with a password if you like); bring it back with the same version or a later one |
| `thorn tailscale status` / `install` / `up` / `web on\|off` | Tailscale on the hub |

Commands that change anything must run as root.

### Spaces and agents

A space runs **Claude Code** by default, as a Remote Control server with
many chats. `--single` gives one conversation that you can also type into
on the terminal. `--local` (or Remote Control off in the *Claude app*
card on its page, or `sudo thorn claude remote SPACE off`) leaves
Remote Control out altogether: one conversation, reached only from the hub,
through the web UI's terminal or `thorn attach`, and not shown in your
Claude account's session list. Options for Claude Code go after `--arg`:

```sh
sudo thorn new fig --arg=--permission-mode --arg=acceptEdits
```

**Codex** (OpenAI's coding agent) runs in a space too: install it once
(`sudo thorn agent install codex`, or Settings → Codex; OpenAI's installer, into
`/opt/codex`, where spaces can run it but not change it), then

```sh
sudo thorn new fig --agent codex        # creates "fig-codex"
sudo thorn login fig-codex              # a page and a code to enter there
echo "$OPENAI_API_KEY" | sudo thorn login fig-codex --api-key   # or a key
```

One space can run both: `sudo thorn new fig --agent claude,codex`, or
`sudo thorn agent add fig-claude codex` later (sign it in with
`sudo thorn login fig-claude --agent codex`). Each agent runs as a user of
its own on the hub, so neither reads the other's sign-in or chats; on the
machines both log in as the space, with the same logins, root and secrets.

A space can also have several agents of one kind, each signed in to an
account of its own (a work and a personal one, say):

```sh
sudo thorn agent add fig-claude claude --as work    # "claude.work"
sudo thorn login fig-claude --agent claude.work
sudo thorn chat new fig-claude --agent claude.work --message "..."
```

On the web, the space's **Agents** card adds one, and a new chat asks
which one it is with. Each is a Unix user of its own on the hub, as any
agent is: none reads another's sign-in or chats. It works for Claude Code
and for the agents whose chats are on the hub (Codex, Antigravity,
OpenCode, Grok, other ACP agents). Remote Control is one setting for all
of a space's Claudes; Codex's and Antigravity's own apps reach the
space's first of the kind. Which accounts you may hold and use side by
side is for each service's terms to say; blackthorn never switches
accounts by itself.

A space's agents do not see each other's chats. To let them, turn on
**Chats between agents** on the space's page (or `sudo thorn agent
share-chats SPACE on`): the hub then keeps each agent a read-only copy of
the others' chats as Markdown (what was said and the commands run, the
40 newest of each agent, the space's secrets masked), refreshed about
every minute, in `/var/lib/blackthorn/peers/KEY/`, which only that agent's
user may open; the agent's instructions say where. It is reading only:
agents do not message each other or hand each other work. What you told
one agent, the others can then read, so it is the space's setting and
takes a code to change.

**Mailboxes** are the lighter way for a space's agents to work together
(the space's page, or `sudo thorn agent mail SPACE on`; off unless turned
on). An agent writes a letter into the `.outbox` folder of its work folder
(`To: NAME`, an optional `Subject:`, then the text); the hub delivers it
within about a minute to the inbox of the agent it is for, saying who it
is from, and the agent's instructions say how. Nothing wakes the reader:
it reads when it next looks, or when you tell it to check its mail, so
agents cannot keep each other running. The space's page shows every
letter (`sudo thorn agent mail SPACE` too). A letter holds 32 KB, an agent
sends 30 an hour, a box keeps its 200 newest. A letter is a request from
another agent, and the instructions say so; all the same, an agent may do
for another what only it is allowed, so mailboxes are for agents you trust
alike.

Codex reads its instructions from `AGENTS.md`, runs Codex without
Codex's own sandbox (the space already is one: its own user, firewall and
logins) and with Codex asking before commands it is unsure of. Its chats
are on its page in the web UI: start as many as you like, each a
conversation of its own, and continue any of them later. The page shows
what Codex says, the commands it runs with their output, and the files it
changes; when Codex asks to run something, the chat shows what and offers
**Allow once**, **Allow for this chat**, **Decline** or **Decline and
stop**.

Add files to a message with **+**, by dropping them on the box, or by
pasting a picture. Files are saved in the space's work folder, under
`.uploads/`, with the same 10 MB limit as Claude chats. Codex shows
pictures to the model. For any other file, Codex gets its path and opens
it itself.

Each chat has its own model and reasoning effort, picked under the
message box from the models your Codex account offers. A change applies
from your next message. A message sent while Codex works goes into what it
is doing. The same from the command line:

```sh
sudo thorn chat ls fig-codex
sudo thorn chat new fig-codex --message "Why is nginx restarting?"
sudo thorn chat show fig-codex 0199a2          # the start of a chat's id
sudo thorn chat send fig-codex 0199a2 "Check the logs from last night too"
sudo thorn chat send fig-codex 0199a2 "What is this?" --file shot.png
sudo thorn codex models fig-codex              # its models and efforts
sudo thorn chat send fig-codex 0199a2 "Think harder" --model gpt-5.5 --effort high
sudo thorn chat answer fig-codex 0199a2 1 accept
```

Behind the page, the space runs `codex app-server` (Codex's own interface
for programs, the one its editor extensions use) through a small bridge
the hub reaches over a socket; the space's terminal shows the bridge's log.
The commands it runs are recorded like Claude's.

**The Codex app** on your phone or computer can reach a Codex space too,
through OpenAI's Remote Control (experimental in Codex): turn it on in the
space's *Codex app* card, or `sudo thorn codex remote SPACE on`. Codex then
connects out to OpenAI's relay; nothing connects in. Pair each device with
a short-lived code from the same card (it asks for your authenticator
code, then pops the code up), or `sudo thorn codex pair SPACE`,
entered in the Codex app under Settings › Connections, add a device. The
app must be signed in to the same ChatGPT account. It works for the
ChatGPT account the space is signed in with (not with an API key). The
card lists the devices paired and removes them (`thorn codex devices` /
`unpair`). The app lists the space under the hub's host name, its chats in
the space's folder. It is the same Codex, so a chat renamed, archived or
deleted in the app is so on the hub too, and the other way round. Each
Codex space is a Codex of its own to the app, so a device is paired with
each space; a pairing lasts through restarts.

```sh
sudo thorn codex remote fig-codex on
sudo thorn codex pair fig-codex        # Pairing code: ABCD-EFGH
sudo thorn codex devices fig-codex
```

**Antigravity** (Google's coding agent, the Antigravity CLI `agy`) runs in
a space the same way, its chats on the web page: install it once (`sudo
thorn agent install antigravity`, or Settings → Antigravity: Google's build,
checked against the SHA-512 Google lists, into `/opt/antigravity`, where
spaces can run it but not change it), then

```sh
sudo thorn new fig --agent antigravity        # creates "fig-antigravity"
sudo thorn login fig-antigravity              # a Google page, then paste its code
sudo thorn login fig-antigravity --api-key    # or a Gemini API key on standard input
sudo thorn chat new fig-antigravity --message "Check the disk space on fig"
sudo thorn chat ls fig-antigravity
```

A Google account signs in through `agy acp --login`, which the hub runs for
the space: open the page it shows on any device, then paste the code Google
gives (on the space's page, or at `thorn login`). Google's terms for
Antigravity apply: an account is one person's, not shared between people. A
Gemini API key from Google AI Studio goes to the space's
`~/.local/share/blackthorn-acp/env` (600), for Antigravity's environment.
Antigravity reads its instructions from `AGENTS.md`, asks before what it is
unsure of (the chat shows what and waits for your answer, as for Codex),
and `thorn chat` works on its chats as on Codex's.
Every chat is at `/space/SPACE/AGENT/chat/ID` (`claude`, `codex`,
`antigravity`, or an agent of your own); addresses from before v0.38 lead
there.

Each chat has its own model and thinking level, picked under the message
box or with `--model` and `--effort`, from what Antigravity offers the
account (`thorn antigravity models SPACE`). A level the model does not take
is left as the model has it.

A message sent while it works is **queued**, up to 20 a chat, and goes when
the message before is done. The page lists what waits; **Remove** takes one
back. When you stop the work, when it fails, or when the space restarts,
the queue waits for **Send now** (`thorn chat resume SPACE CHAT`;
`thorn chat unqueue SPACE CHAT NUMBER` takes one back), and a new message
goes before it.

Every command it runs here is a new `ssh ...`, so it asks often. The
space's *Permission requests* card (or `sudo thorn antigravity allow SPACE
ask|ssh|all`) lets the hub answer some by itself, with no restart:

- **ask** (the default): each waits for you.
- **ssh**: a command made only of `ssh` and `scp` to the space's machines
  (joined by pipes or `&&` if need be) is allowed, as long as nothing in it
  runs here: no `$(...)`, no ssh options beyond timeouts and the like, no
  other user, and files here only in `/tmp`. What it does on a machine is
  then up to the access the space has there. Anything else still asks.
- **all**: nothing asks; the space is marked as skipping permission
  prompts, as a Claude space with `bypassPermissions` is.

Allowing more needs an authenticator code on the web; going back to ask
does not. Each request allowed this way is noted in its chat.

**Remote Control for the Antigravity app** (antigravity.google.com) is off
unless you turn it on, on the space's *Antigravity* card (which also holds
its permission requests) or with `sudo thorn antigravity remote SPACE on`;
`--name NAME` (or Rename on the card) sets the name the app lists it
under, its Remote Control name unless set. Neither restarts anything: the
bridge follows within seconds, running `agy remote-control serve` in the
space (its sandbox, work folder and keys) with a home of its own
(`~/.local/share/blackthorn-acp/app`, given the space's sign-in and
rules). So the app's chats are its own, apart from the hub's: Antigravity
keeps a chat being worked on in each process's memory, and one chat
continued from both would go two ways. It connects out to Google over
HTTPS; nothing connects in. The app's chats answer their permission
requests in the app, and are not in the hub's chat list or log (what they
run on set-up machines is recorded there as always). The space's
instructions are also Antigravity's global rules (`~/.gemini/GEMINI.md`),
which chats that do not start in its work folder read.

v0.25 ran Google's Gemini CLI here instead; Google stopped serving Gemini
CLI to personal accounts in June 2026 (it answers "This client is no
longer supported"), so v0.26 runs Antigravity. Installing Antigravity
removes the Gemini CLI v0.25 installed; a space made with `--agent gemini`
no longer starts: remove it and make an Antigravity one.

Behind the page, the space runs `agy acp`: Antigravity speaks the [Agent
Client Protocol](https://agentclientprotocol.com) on its standard input and
output, to a bridge (`thorn _acp`) like Codex's. The bridge gives the agent
no files or terminals of its own (it uses its own tools, in the space),
keeps the chats in the space's `~/.local/share/blackthorn-acp`, and loads a
chat again when the space restarts. Any other agent that speaks ACP runs
the same way with `acp = true` (below). One space can run Claude, Codex,
Antigravity and other ACP agents together, each with chats of its own.

**OpenCode** (the open source coding agent, which works with many model
providers) and **Grok Build** (xAI's) run in a space the same way since
v0.39, behind the same bridge: install one once (`sudo thorn agent install
opencode`, or Settings → OpenCode: the version the ACP registry lists, from
OpenCode's own releases, checked against the registry's SHA-256, into
`/opt/opencode`; `sudo thorn agent install grok`, or Settings → Grok Build:
xAI's installer), then

```sh
sudo thorn new fig --agent opencode           # creates "fig-opencode"
sudo thorn login fig-opencode                 # OpenCode's own `auth login`: pick a provider
sudo thorn new fig --agent grok               # creates "fig-grok"
sudo thorn login fig-grok                     # `grok login --device-auth`: a page and a code
sudo thorn login fig-grok --api-key           # or an xAI API key on standard input
sudo thorn chat new fig-grok --message "Check the disk space on fig"
```

These two sign in with **a command of their own**, which the hub runs as
the space's user: at your terminal with `thorn login`, or from the space's
page, which shows the command's terminal: what it prints (a link it shows
gets a button), a line to answer it with, and the keys its menus take. Once
the command ends well, the space starts. OpenCode starts before any
sign-in (nothing of its tells the hub from outside whether it has an
account with a provider), and its page keeps **Sign in again** at hand
for each provider you add; when an agent answers that it needs signing
in, its space shows *needs login*. An xAI API key goes to the space's
`~/.local/share/blackthorn-acp/env` (600), as `XAI_API_KEY`.

OpenCode, as it comes, runs commands and changes files **without asking**
(Grok and the others ask, and the chat waits for your answer): the hub
counts an OpenCode space as one that skips permission prompts, and warns
when such a space has root. OpenCode's own settings can make it ask (its
`permissions`, in the space's `~/.config/opencode/opencode.json`); see
OpenCode's documentation.

A Codex or Antigravity chat has two views. **Try the new view**, at the top
of a chat, shows this browser's chats in one built on
[assistant-ui](https://github.com/assistant-ui/assistant-ui): what is
selected or opened stays so while an answer is written, and the messages
scroll apart from the message box. **Classic view** goes back. Both do the
same things; code is not coloured in the new one, and Claude's chats have the
classic view only.

Other terminal agents can run in a space too; you use them through
`thorn attach`, the web UI's terminal view, or `thorn screen`/`send`.
Declare them in the configuration:

```toml
[agents.aider]
bin = "/usr/local/bin/aider"
args = ["--no-auto-commits"]
instructions = "CONVENTIONS.md"   # where it reads its instructions

[agents.goose]                     # an agent that speaks ACP: chats on the web page
bin = "/usr/local/bin/goose"
args = ["acp"]
acp = true
login = ["configure"]              # its sign-in command, after bin (optional)
key_env = "GOOSE_API_KEY"          # the variable an API key reaches it in (optional)
```

An ACP agent signs in like OpenCode and Grok: `thorn login SPACE`, or
*Sign in* on its page, runs its sign-in command in a terminal the hub
shows. Without `login`, the hub runs what the agent itself names over the
protocol as its sign-in "in a terminal" (its own command with the
arguments and variables it gives), if it names one; an agent says so when
it starts, so start the space once first. With `key_env`, `thorn login
SPACE --api-key` and the page take an API key instead. An entry named
`opencode` or `grok` stands in place of blackthorn's own (with `acp =
true`, behind the bridge with your `bin` and `args`).

Every space gets an instructions file (`CLAUDE.md`, or the agent's own)
listing what it can reach, as whom, and the rules of the hub.

### Logins

The hub decides *which* machine a space reaches; what the space may do
there is up to the login it uses. If that login is root, an agent misled by
text it read (or simply wrong) runs as root, and from that machine it can
also reach the internet past the hub's firewall. So the real limit has to
be on the machine.

`thorn host setup NAME` sets a Linux machine up so that each space has
logins of its own there. blackthorn logs in as the machine's own login
(root, or a user with sudo without a password) and:

- has sshd also read key lines from `/etc/ssh/blackthorn/<user>`, and
  take blackthorn's certificates (see *SSH certificates* below), both
  where only root writes, so no space can change its own lines;
- puts a logger in front of every blackthorn key (`command=` in the key
  line), so every command is recorded, under the space's own user, in
  `/var/log/blackthorn/commands.log`, which only root reads. Not in the
  system log: every space's login reads that, and spaces must not see
  what other spaces run. What spaces run with sudo goes to
  `/var/log/blackthorn/sudo.log` for the same reason;
- installs sudo if missing, and checks for rootless Docker (Debian and
  Ubuntu with Docker's packages for now).

Then each space gets, with keys of its own (`from="<hub>",restrict`):

- **`bt-<id>`**, an ordinary user: its home and `/srv/<space>` are its
  own, and it runs its own containers (rootless Docker, apart from the
  machine's) and services (`systemctl --user`, lingering). No sudo. Ports
  below 1024 are not its to open.
- **`bt-<id>-ro`**, which only looks: in the `adm` and `systemd-journal`
  groups, so it reads `/var/log` and `journalctl`; with sudo for the Docker
  commands that only read (`docker ps`, `logs`, `stats --no-stream`,
  `images`, `top`, `system df`), of the machine's Docker and of its own
  user login's; and it reads `/srv/<space>`. Not in the list, on purpose,
  because each amounts to root or hands out secrets: the `docker` group,
  `docker exec`, `run`, `cp`, `compose`, `docker inspect` (environment
  variables hold passwords), `apt`, `systemctl restart`.
- **root**, only when you give it: `bt-<id>` may then use sudo for
  anything, for a time (15 minutes to 72 hours) or until you take it back.
  When it ends, the space goes back to its usual login at once (its open
  connections are cut, with what they ran as root); its chats go on. With
  a time, the machine also takes root back by itself, even if the hub
  cannot reach it then. What root did meanwhile (packages, configuration,
  timers) stays: `/var/log/blackthorn` has every command.

**Root on approval** is the careful way to give root: the space logs in
as its user, and may use sudo for one program alone, `blackthorn-ask`. It
asks with the whole command (and any script on its standard input, up to
1 MB); the ask waits on the machine; the hub, which keeps an SSH
connection open to it (the machine never connects back), shows it under
*Approvals*, on the chat's page, and in a notification. What you approve
runs as root exactly as it was shown; what you refuse, or leave for 10
minutes, does not. Signs worth a second look (a downloaded script, decoded
text, `rm -rf`, keys) are pointed out, not refused. Deciding needs a browser
unlocked as for typing into chats, and *manage* on the space; every ask
and decision goes to the space's log.

On each of its machines, a space has a usual login, user or read-only, and
root on top for a time. Change either at once, on the space's page or with
`thorn access` and `thorn root` (`--host` when it has several machines);
going up needs an authenticator code on the web, going down does not. New
spaces get root on their machine for 8 hours, then user; a machine added
later (`thorn connect`) starts read-only. One space at a time has root on a
machine. Each machine has a user key of its own, and the space's agent
holds it only while the space may log in there as more than read-only.

blackthorn sets up machines it reaches as root by itself (once an hour
until it works). One it reaches as an ordinary user cannot be set up that
way: its spaces log in as that user, with all that user can do, and no
root. To set it up anyway, `thorn host setup NAME --print` prints the
script; run it there as root (it also lets blackthorn's key log in as
root), then `thorn host setup NAME --verify`. Run the setup again after
the machine moves address.

A setup does not pull a machine out from under a chat at work on it: a
space that was logging in there keeps that login until its own are made,
and blackthorn first logs in as each new login itself, as the space will,
before switching the space to it. One that does not get in stays as it
was, with the reason on the machine's page, and is tried again. Where sshd
lets only some users or groups in (`AllowUsers`, `AllowGroups`), the setup
puts the spaces' logins in a group that is there for SSH alone
(OpenMediaVault's `_ssh`, for one), or else stops and says so.
OpenMediaVault also writes `/etc/ssh/sshd_config` anew whenever its SSH
settings are saved: copy the lines blackthorn put at its top into those
settings' extra options.

### SSH certificates

On a set-up machine, the spaces and blackthorn itself log in with
**certificates** instead of keys the machine lists. The setup makes the
machine's sshd trust blackthorn's certificate authority
(`/etc/ssh/blackthorn/ca.pub`) for the names in
`/etc/ssh/blackthorn/principals/<login>`, each line with the hub's
addresses and the logger, as the key lines were. A machine whose sshd
already trusts another authority keeps the key lines.

- A space's key exists only in memory (`/run`), made again at every
  boot. Its agent holds one certificate naming the logins it has now
  (its user login on one machine, its read-only login on another), good
  for ten minutes and renewed every minute while it may work there.
  Taking a machine away, or lowering a login, changes the next
  certificate, and the old one is useless within minutes.
- blackthorn's own management login gets a certificate the same way.
  Its key line stays in the machine's `authorized_keys` until you remove
  it: **Remove the key line** on the machine's page (or
  `thorn host drop-key NAME`) checks that a certificate alone logs in,
  then removes it. After that, nothing stored on the hub opens the
  machine by itself.
- Every certificate has a serial, written to
  `/var/log/blackthorn/certs.log` on the hub and to the machine's sshd log
  when it is used. A serial on a machine that the hub did not log is a
  certificate someone else signed.

The hub CA's private key is in `/etc/blackthorn/ca`, root's alone, so
whoever has root on the hub can sign certificates while they have it.
The **recovery key** is for after: make it once (Settings → SSH
certificates, or `thorn ca recovery`), keep it away from the hub (a
password manager, or paper), and the machines trust it too. After a
break-in, on a new hub restored from an export:

```sh
sudo thorn ca rotate --recovery-key recovery.key   # a new hub CA, sent to every machine
sudo thorn ca recovery --replace                   # the old recovery key has been used
```

The old hub CA stops working on every machine reached; `thorn ca push
--recovery-key FILE` reaches the rest later. `thorn ca status` shows the
CAs, the machines that trust them and the latest certificates.

### Secrets

The keys and passwords a space's programs need (an email service's API
key, a database password) should never pass through a chat: whatever an
agent prints reaches its provider. Give them to blackthorn instead, on
the space's page (**Secrets**) or with

```sh
sudo thorn secret set shop resend --url https://resend.com/api-keys --note "sending only, shop.example.com"
# the value is asked for, hidden (or read from standard input)
```

- The hub keeps the value sealed (ChaCha20-Poly1305, under a key of its
  own in `/etc/blackthorn/secrets.key`, root's) and never shows it again:
  a secret can be replaced or removed, not read back.
- On each of the space's machines it is
  `/etc/blackthorn/secrets/<space id>/<name>`, root's, readable only by
  that space's own logins. A unit given with `--restart` is restarted when
  it changes, if the space could restart it itself: one of its own user
  units, a system unit that runs as its login, or any while it has root
  there (whoever may manage a space cannot have root restart sshd).
- The space's instructions name each secret, where it is, and how
  programs take it without the value passing through the agent (a
  `*_FILE` setting, Docker Compose `secrets:`, systemd `LoadCredential=`,
  or a start script that reads it into a variable).
- Every minute, what the chats wrote and ran is searched for the values
  (the latest, and the one before for a day). A secret seen there is
  masked on the web as `[secret: name]`, marked on its space's page,
  written to the space's log, and notified: replace it.
- Each secret can carry the address to make a new one and a reminder to
  replace it after some days. Settings lists every secret on the hub: the
  list to go through if the hub was broken into.

A space that runs a program can make it print the secret, and a space
with root on a machine reads everything there, so give each secret the
least it needs (a sending-only key, one domain) and keep it easy to
replace.

### macOS and Windows machines

blackthorn manages macOS and Windows machines too, more simply: their
spaces log in as the account blackthorn was given there, with everything
it may do (its files, its keys, `sudo` if it needs no password). Logins of
each space's own, root for a time and root on approval are for Linux
machines. Give blackthorn an account made for it, with only what its
spaces need.

- **macOS**: turn on Remote Login (System Settings → General → Sharing),
  then add blackthorn's key line to that account's
  `~/.ssh/authorized_keys`. Spaces are told it is macOS (zsh, BSD tools).
- **Windows**: install OpenSSH Server and start it, in PowerShell as
  administrator (the install can take several minutes; where it cannot use
  Windows Update, install the MSI from
  [Win32-OpenSSH's releases](https://github.com/PowerShell/Win32-OpenSSH/releases)
  instead):

  ```powershell
  Add-WindowsCapability -Online -Name OpenSSH.Server~~~~0.0.1.0
  Start-Service sshd; Set-Service sshd -StartupType Automatic
  # only your tailnet may reach port 22
  New-NetFirewallRule -Name sshd-tailnet -DisplayName 'OpenSSH (tailnet)' -Direction Inbound -Protocol TCP -LocalPort 22 -RemoteAddress 100.64.0.0/10 -Action Allow
  ```

  Then, for an administrator account, the key line goes in
  `C:\ProgramData\ssh\administrators_authorized_keys`, which only
  Administrators and SYSTEM may change; for another account, in its
  `%USERPROFILE%\.ssh\authorized_keys` (both exist only once sshd has
  started). The machine's page in the web UI has the PowerShell commands.
  Tested on Windows 10 IoT LTSC with Win32-OpenSSH 10.4, and on macOS 26.4.

A space works on Windows through SSH with a key, which does not carry your
Windows password: the network drives you map (and `\\server\share` paths)
are not there for it. To have it work on a NAS's files, add the NAS to the
space as a machine of its own. Its instructions say so, and to run more
than a line as a PowerShell script saved as UTF-8 with a BOM.

`thorn host check NAME` (or Check login on its page) finds out which it is,
and on Windows whether its SSH server runs commands in cmd.exe or
PowerShell; the spaces' instructions say so, with how to quote for it. The
commands a space runs there are recorded on the hub as on any machine, but
not in the machine's own log.

### What a space did

Every shell command a Claude space runs is copied from its chats into
`/var/log/blackthorn/<space>.log` once a minute, by root: `thorn log SPACE`,
or the space's *Activity* card. The chats belong to the space and it could
rewrite them; the copy is root's, and a chat that shrinks is noted.

### Copies and tools on the hub

A space works on its machines, but what it reads there passes through the
hub: a file it edits is copied here and back, and its chat holds what it
looked at. Its instructions have it keep copies only in `/tmp/copies` (in a
`/tmp` of its own), which loses anything a day old, and delete them when
the task is done; and move files from one machine to another by streaming
them (`ssh a 'tar cf - ...' | ssh b 'tar xf - ...'`), never kept on the hub.

Nothing is installed on the hub for the spaces. To let them check what
they made (a PDF's pages, an image, a video's frames), install a few tools
yourself, e.g. `apt install poppler-utils`: the instructions list those of
`pdftoppm`, `pdfinfo`, `pdftotext`, `qpdf`, `ffprobe`, `ffmpeg`, ImageMagick,
`exiftool` and `jq` that are there. Each reads files a space gives it, so
keep to these few: poppler-utils is enough to look at PDFs.

### Names in the Claude app

The Claude app lists each Remote Control space as an *environment* named
after its folder, which is its Remote Control name. A chat started with a
name (*New chat*, or `thorn chat new SPACE --name NAME`) is called
`<first 8 characters of its id> NAME` there, e.g. `9cf982e0 web check`, so
it is easy to match with the hub's list. Otherwise it shows under Claude's
title for it, else `<Remote Control name>-<random>` until it has one.

The hub lists chats under Claude's own names and does not rename them: a
running Claude Code keeps its name in memory and writes it back when it
stops. Rename a chat by typing `/rename NAME` in it.

Changing a Remote Control name moves the folder, so the app gets a new
environment. The old one stays in its list, offline, until Anthropic clears
it: Claude Code keeps it on purpose so a restarted space can take its chats
back, and offers no way to delete it.

### Chats on the web

Each chat has a page (click its name on the space's page): Claude's
answers as they come, with code (coloured), lists and tables; the tools it used and
what they gave back, folded; edits as lines out and in. A long chat shows
its latest part first; *Load earlier messages* brings the rest. A new chat
opens on its page.

To type into chats from a browser, unlock it once with your password and
a code; it stays so for `web.session_hours` (24 by default), and the
Account page lists and ends it like a login. Then:

- **Send** a message (Enter on a computer, Shift+Enter for a new line).
- **+**: add files or photos (up to 10 MB each, or paste a picture into
  the box). Pictures show as previews; remove any, or drag them into
  order. They are saved in the chat's folder under `.uploads/` and
  mentioned at the end of the message as `@.uploads/...`, in that order,
  so Claude reads them. Pictures sent this way show in the chat.
- **Model and effort** (under the box): sent to the chat as `/model` and
  `/effort`; the button shows the model of the latest answer.
- **/**: Claude Code's commands, and the space's own commands and skills.
- **While Claude works** you can send more: the page shows it as queued
  until Claude reads it.
- **Stop** while Claude works (Escape), and buttons for the choices when it
  asks a question (allow a command, say). Nothing is typed while it asks.

Typing works for chats the hub runs: those started or continued from the
hub, and a one-chat space's chat. A chat started in the Claude app can be
read along; end it there and continue it from the hub to type. `thorn chat
send SPACE ID TEXT` does the same from the hub.

**Export** (on a chat's page, any agent's) saves the whole chat as one
file, with the hub's secrets masked:

- **Markdown**: what was said, and each tool used with what it gave back.
- **HTML**: one page to keep or send, readable offline, light or dark.
- **JSON**: all of it in blackthorn's shape (`blackthorn.chat/1`: the
  space, agent, model, and each message with its role, the tool, its input
  and output, who sent it from the hub).
- **Chat messages (OpenAI format)**: `{"messages": [{"role", "content"}]}`,
  only what you and the agent said: the form most AI tools import, and
  fine-tuning data.

From the hub: `sudo thorn chat export SPACE ID [-f md|html|json|openai]
[-o FILE]`, for any agent's chat. A Claude chat longer than 64 MB, or a bridged
chat older than its 500 latest turns, loses its start (the file says so).

**Move** (on a chat's page, for who may manage both spaces) takes a chat
to another space. A Claude chat going to a space with Claude moves whole:
its transcript goes there and leaves this space, and it goes on as it was
(continue it from the hub). Any other way (a Codex or Antigravity chat, or
to a space of another agent) it is *carried over*: the chat, as Markdown,
is saved in the other space's `.uploads/`, and a new chat starts there that
reads it and says where it left off; the old chat stays. `sudo thorn chat
move SPACE ID TO`.

**Import a chat** (a card on the space's page, or `sudo thorn chat import
SPACE FILE`) brings one in from a file:

- a Claude Code transcript, `~/.claude/projects/<folder>/<id>.jsonl` on
  your computer: into a space with Claude it comes whole, keeping its id
  (unless the space has it already), and goes on there;
- a Codex session, `~/.codex/sessions/<date>/rollout-<...>.jsonl`;
- a chat exported from a hub (JSON or the OpenAI messages).

Anything but a Claude transcript into Claude is carried over as above.
The web takes files up to 12 MB, the command line 64 MB.

### Sharing spaces

Each space has an owner: the web account that made it (spaces made on the
hub's command line belong to the hub admins). Its owner, or anyone who may
manage it, shares it with other accounts, from its page or `thorn share
SPACE ACCOUNT view|use|manage|none`:

- **view**: read its chats, terminal and state;
- **use**: also type into its chats, answer Claude, start and stop chats
  and the space;
- **manage**: also change its settings and its logins on its machines,
  share it and delete it.

Its owner may also give it to another account (`thorn owner SPACE
ACCOUNT`); the old owner may still manage it. Hub admins (the first
account, and those made with `thorn web user add NAME --admin` or `thorn
web user admin NAME on`) may do everything, and alone see machines, add
machines to spaces and change settings. Other accounts see only the spaces they own or that
are shared with them.

Every message typed into a chat from the hub (the chat page, the
terminal, `thorn chat send`), every answer pressed and every file added is
recorded in the space's log with the account that did it (`thorn log`, the
Activity card), and the chat page shows who sent each.

## Apps

The web UI also comes as an app for Windows, macOS, Linux and Android (and
iOS, built on a Mac): it asks for the hub's address once and opens it in a
window of its own. See [apps/README.md](apps/README.md).

## Backup and moving to a new hub

```sh
sudo thorn export /root/blackthorn.bt      # on the old hub; asks whether to set a password
sudo thorn import /root/blackthorn.bt      # on the new one, after install and thorn init; asks for it
```

The file holds `/etc/blackthorn`, `/var/lib/blackthorn` and
`/var/log/blackthorn`: settings, machine keys, web accounts, every space
with its Claude login and chats, and what the spaces ran. It is written
readable by root only; it holds every secret on the hub, so give it a
password (`--password`; without a terminal, the first line of standard
input) or keep it like one. With a password the whole file is sealed
(Argon2id and ChaCha20-Poly1305, in checked pieces): a wrong password or a
damaged file is refused before anything on the hub changes, and a lost
password cannot be recovered. Only the version of blackthorn that made it imports it (`thorn
update` first, or install that version), so nothing is read by code that
expects something else.

Importing sets aside what the hub has (`/etc/blackthorn.before-import-*`
and so on), stops and removes the spaces' users, unpacks the file, gives
each space a user again, reloads the firewall and starts the spaces. A hub
that already has spaces or machines needs `--replace`. The settings come
along as they were, including the web UI's address: on a hub with another
address, set it again with `thorn config set`.

## Configuration

`/etc/blackthorn/config.toml` (run `sudo thorn apply` after editing):

| Key | Default | Meaning |
|---|---|---|
| `claude_bin` | `/usr/local/bin/claude` | Claude Code binary spaces run |
| `claude_args` | `[]` | Arguments added to every Claude space |
| `capacity` | `8` | Most chats one space runs at once |
| `keep.chat_idle_hours` | `0` | Close a Claude chat's window on the hub after this many hours without a word in it (each takes some hundred MB while open); `0`: never. The chat stays in the lists, and Continue opens it again |
| `keep.archive_days` | `0` | Delete what a deleted space left in `/var/lib/blackthorn/archive` after this many days; `0`: never |
| `keep.upload_days` | `0` | Delete files sent to chats (`.uploads` in a space's folder) after this many days; `0`: never |
| `ssh_from` | `[]` | The hub's addresses as machines see them, for `from="..."` in key lines. Empty: the hub's source address on the route to each machine |
| `never_manage` | `[]` | Addresses blackthorn refuses to manage and always drops (your tailnet control server, password manager...) |
| `egress.https_anywhere` | `true` | Allow HTTPS to any address on the internet (Claude Code needs Anthropic, whose addresses change); never to private, tailnet or link-local ones. See the threat model |
| `egress.dns` | `[]` | DNS servers spaces may use; empty means those in `/etc/resolv.conf` |
| `inbound.admin_from` | `[]` | If set, only these addresses may reach SSH and the web UI |
| `inbound.ssh_port` | `22` | The hub's SSH port |
| `inbound.deny_from` | `[]` | More addresses to drop (managed machines are always dropped) |
| `web.listen` | `[]` | Where the web UI listens; empty: off |
| `antigravity_bin` | `/usr/local/bin/agy` | Antigravity CLI binary Antigravity spaces run (`thorn agent install antigravity` links it) |
| `agents.<name>` | | Other agents: `bin`, `args`, `instructions`, `acp` (speaks ACP: chats on the web page), and for an ACP agent `login` (its sign-in command's arguments) and `key_env` (the variable an API key reaches it in) |

## With Tailscale or Headscale

The **Settings** page (or `sudo thorn tailscale`) installs Tailscale with
its own installer, signs the hub in to Tailscale's coordination server (a
sign-in link shows there), shows its state, and turns on Tailscale's own
web interface (port 5252 on the hub's tailnet address, limited like the
web UI by `inbound.admin_from`), with a link to it and to the admin
console. It keeps the hub's DNS settings (`--accept-dns=false`). For
Headscale, a tag or other options, run `tailscale up` yourself:

- Join the hub to the tailnet with its own tag, Tailscale SSH off, and
  without accepting routes others advertise:
  `tailscale up --advertise-tags=tag:blackthorn --ssh=false --accept-routes=false`.
  Do this before installing blackthorn: the web UI then listens on the
  tailnet address only.
- In the tailnet policy, let your own devices reach `tag:blackthorn` on the
  admin ports, let `tag:blackthorn` reach your servers on port 22, and
  nothing else. The hub's own firewall enforces the same, in case the
  policy is wrong.
- Register machines by their tailnet IP. The key line then carries
  `from="<hub's tailnet IP>"` automatically.

### Machines on the internet, outside your tailnet

A machine you would rather not put on your tailnet (a VPS for a while,
say) can be added at its public address. The hub reaches it through your
router's NAT, so it never sees the hub's own address, and a `from="..."`
line would shut blackthorn out: its key lines (and its spaces' logins and
certificates there) then carry no address limit. blackthorn turns the limit
off by itself when it adds a machine at a public address from behind NAT;
the machine's page says so, and *Remove the address limit* / *Limit to the
hub's address* (or `sudo thorn host limit fig off|on`) change it.

Without the limit a key works from anywhere: a space's agent that copied
its key out could log in from elsewhere, past the hub's blocks. Allow SSH
to such a machine only from your own address at its firewall (on
DigitalOcean, a Cloud Firewall), or put it on the tailnet when it stays.

### Starting on a LAN, moving to a tailnet later

Everything works on a plain LAN: the web UI listens on every address, and
each key line is limited to the hub's LAN address (the address it uses to
reach that machine). Give the hub a fixed LAN address (a DHCP reservation),
since the key lines depend on it. To move to a tailnet later:

1. Join the hub (and the machines) to the tailnet, as above.
2. On the Settings page (or with `sudo thorn config set`), set `web.listen`
   to the hub's tailnet address and `inbound.admin_from` to your devices'
   tailnet addresses.
3. For each machine: `sudo thorn host set-address fig root@100.72.0.3`
   (or *Address* on its page in the web UI), and replace its line in
   `authorized_keys` with the new one it prints.
- Do not manage the machine that runs your control server, and list it in
  `never_manage`: whoever controls it controls who can reach the hub.

## Files

| Path | Contents |
|---|---|
| `/etc/blackthorn/config.toml` | Configuration |
| `/etc/blackthorn/keys/` | One private key per machine (root only) |
| `/etc/blackthorn/web-users.toml` | Web accounts: password hashes, TOTP secrets (root only) |
| `/var/lib/blackthorn/state.toml` | Machines, spaces and their machines, blocks (root only; use `thorn`) |
| `/var/lib/blackthorn/spaces/<key>/` | Space home: agent config, credentials, conversations |
| `/var/lib/blackthorn/archive/` | Removed spaces |
| `/etc/systemd/system/blackthorn-*` | Units installed by `thorn init` |

The web API logs every action (who, from where, what, result) to the
journal: `journalctl -u blackthorn-api`. When each space's agent started,
how it ended, and what the Codex and ACP bridges report are there too:
`journalctl -t blackthorn-space` (a space's terminal keeps only its last
screens).

## Hardening the hub

blackthorn limits what spaces can do. Protecting the hub itself is up to
you:

- Run it as a dedicated VM. Put a firewall *outside* it too (for example
  the Proxmox VM firewall): no inbound connections except your admin
  network. Remote Control needs no inbound port.
- Reach it for administration only over a private network (such as a
  tailnet), from devices listed in `inbound.admin_from`.
- Turn on `thorn harden ssh`.
- On managed machines, prefer a non-root user for the hub's key.
- Protect your Claude account with strong authentication: anyone signed in
  to it can drive your spaces through Remote Control.

## Development

```sh
cargo test                       # unit tests
sudo cargo test -- --ignored     # also checks the generated rules with `nft -c`
tests/e2e/run.sh                 # full test in throwaway Docker containers
```

The new chat view is `web/chat.jsx`; what it builds into, `src/assets/chat.js`,
is committed, so `cargo build` needs no Node. After a change, or an update of
assistant-ui: `cd web && npm ci --ignore-scripts && npm run build && npm test`
(the test needs `npx playwright install chromium`; CI runs it, and fails if
the build was not committed).

The end-to-end test starts a systemd container as the hub, two SSH targets
and an "admin laptop", and checks isolation between spaces, the inbound
firewall, the web UI (login, CSRF, step-up codes, Claude sign-in), spaces on several machines,
blocks, renames, SSH two-factor with its automatic undo, reboots and
removal, using a fake `claude`.

### Translating

The web UI's text is marked in the source: `t("Activity")`,
`tr!("Moved {chat} to {space}.", chat = id, space = name)` in Rust,
`t("Copied")` in `src/assets/app.js`. Each language is one file,
`src/i18n/<lang>.toml`, of `"English" = "translation"` lines;
`tests/i18n/missing.py <lang>` prints what a language lacks, ready to fill
in. `cargo test` fails if any language misses a message or changes its
`{parts}` or tags, so every page is translated whole. See
[src/i18n/README.md](src/i18n/README.md).

## License

[MIT](LICENSE). blackthorn is an independent project, not affiliated with
Anthropic.
