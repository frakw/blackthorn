# Changelog

What changed for someone who runs a hub, newest first. Versions before
0.34 are in the tags' commits (`git log v0.32.0..v0.33.0`).

Updating: the Settings page's **Update** button, or `sudo thorn update`.
An update keeps the version it replaces, checks at its end that the hub
answers and goes back by itself if it does not; `sudo thorn update
--rollback` says what going back by hand means, and `--yes` does it. An
export from an older version can be
imported into a newer one.

## 0.41.1 (2026-12-26)

- An agent of a space can be renamed, to tell several apart: **Rename**
  in the space's Agents card, or `thorn agent rename SPACE AGENT NAME`
  (`claude` becomes `claude.work`). Its sign-in and chats stay.
- Mailboxes: a space's agents can leave each other letters (off unless
  turned on: **Mailboxes** on the space's page, or `thorn agent mail SPACE
  on`). An agent writes a letter into its `.outbox`; the hub delivers it
  to the other's inbox within about a minute, saying who it is from.
  Nothing wakes the reader. The space's page shows every letter.

## 0.41.0 (2026-12-26)

- A space can have several agents of one kind, each signed in to an
  account of its own: two Claudes, three Codexes. Add the kind again on
  the space's Agents card and name it, or `thorn agent add SPACE claude
  --as work`; it is `claude.work` wherever an agent is named (`--agent
  claude.work`, the chats' addresses). A new chat asks which one it is
  with, on the space's page and on the Chats page; lists say which one a
  chat is with. Each is a Unix user of its own, as every agent is.
  Remote Control is one setting for all of a space's Claudes; the Codex
  and Antigravity apps reach the space's first of the kind. The hub never
  switches accounts by itself.
- A space's agents can read each other's chats, where the space says so
  (off unless turned on: **Chats between agents** on its page, or `thorn
  agent share-chats SPACE on`). The hub keeps each agent a read-only copy
  of the others' chats, as Markdown with the space's secrets masked,
  refreshed about every minute; the agent's instructions say where. Agents
  do not message each other.

## 0.40.2 (2026-12-25)

- Logging in could end on "that code was used already" though it had
  worked: the browser had sent the form twice (seen in Edge). The
  form is sent once now, and the login page sends a browser that is logged
  in on to the page it wanted.
- The login page says a wrong login and a used code in its own language.

## 0.40.1 (2026-12-25)

Found on a hub in use, after its update to 0.40.0.

- Long Codex and Antigravity chats: an open page fetched the whole chat
  again every few seconds (6 MB for one of them) when nothing had happened
  in it since the hub's update. It now asks only whether something changed,
  and opens with the latest 600 messages and commands instead of all;
  "Show earlier messages" brings more.
- Every page of the web opens faster: the hub asked systemd about each
  agent on its own, and each agent's program for its version every time.
- A question of Claude Code's with empty lines around it showed as an
  empty box.
- A space with one agent that is no longer supported shows how its other
  agents stand, not "no longer supported" for all of them.
- Chats of a space signed out of Claude say so, in the lists and on their
  page, with the way to sign in. They showed as running.
- The Machines page and the map's list say when the hub could not log in to
  a machine; only `thorn doctor` did.
- `thorn doctor` names agents that are no longer supported, and a machine
  once instead of twice.
- **Bold** text with code in it is bold.

## 0.40.0 (2026-12-25)

Holds what 0.37 to 0.39 were to be; those were not released on their own.

- **OpenCode** and **Grok Build** are agents blackthorn knows by itself:
  Settings installs them, a space can be given them. New: so far they
  were tried against stand-ins of the two programs only.
- Any ACP agent can sign in from the hub: its own sign-in command runs in
  a terminal the space's page shows (or at yours, with `thorn login`).
  `[agents.NAME]` in `config.toml` takes `login` (the command) and
  `key_env` (the variable an API key reaches it in).
- A space whose agent answers that it must be signed in says "needs
  login" instead of failing.
- Every chat is at `/space/NAME/AGENT/chat/ID`; the old addresses lead
  there.
- `thorn chat …` works on every agent's chats (`--agent`), and `thorn
  agent status|install` on every agent's program. The old spellings
  (`thorn codex …`, `thorn antigravity …`) still work.
- `thorn doctor` checks what the hub needs to work and says what to do
  about each finding; `thorn doctor --report` adds what someone helping
  you needs to see, with e-mail addresses and long keys cut short.
- A notice when a chat's agent asks something and waits for your answer
  (Claude, Codex, Antigravity and the others); over HTTPS, tapping it
  opens the chat.
- What you typed into a chat and did not send comes back after a reload
  or a login that ran out (kept by the browser tab, gone when it closes).
- The web UI can be put on a phone's home screen: it has a manifest and
  icons, and opens there in a window of its own.
- The forms offer only the agents whose program is installed, and say
  where the others come from.
- A page for a space, a machine or an address that is not there leads to
  where such things are listed.
- The terminal view of a bridged agent shows no e-mail address.
- `thorn init` names missing packages for apt, dnf or pacman.
- Inside: one table now says how each agent is driven, signed in and
  reached, and the code is in files by what it is for.

## 0.36.0 (2026-12-25)

- Updates are safe to try: the replaced version is kept, the last step
  checks that the hub answers, and a failed update goes back to the
  version it started from. `thorn update --rollback`.
- `[keep]` in `config.toml`: idle Claude chats' windows, what deleted
  spaces left behind and sent files go after a time you set (off unless
  set).
- An agent still running the thorn from before an update says so, with
  the restart that ends it.
- When an agent started, how it ended and what its bridge reports are in
  the journal; web requests that failed or took over a second too.
- A panic ends the API service and the bridges, and systemd starts them
  again, instead of leaving them half alive.
- ACP bridge (Antigravity): a message for a chat that must be loaded
  first waits its turn and stays saved until it is in the chat; an agent
  that goes on when told to stop is not waited on for ever; a turn that
  ends badly keeps what was said; a chat list cut short is not taken for
  an empty one.
- A notice that could not be sent is tried again, for a day.
- `thorn rm` can be run again after a delete that failed, and takes the
  space's activity log with it.
- An export from an older version is taken, and checked whole before
  anything is touched.
- No page scrolls sideways on a phone.

## 0.35.0 (2026-12-25)

- A space's state is what its terminal shows: one stuck at a question of
  Claude's own (a login, a trust prompt) says "waiting for you" instead
  of "running", and a message Claude did not take is said so.
- Enter confirms a dialog in a space's terminal only if it is still the
  same question.
- No page scrolls sideways on a laptop.

## 0.34.0 (2026-12-25)

- Codes from an authenticator app: a code that was used already says so
  (a code is accepted once, and its second use looked like a wrong code);
  one code logs in and unlocks chats.
- Chat view: what the agent did between two answers is one closed line;
  a sent message keeps its files under its text.
