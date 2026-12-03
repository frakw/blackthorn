# Translating blackthorn's web UI

Every message people read on the web UI is written in English in the
source, and that English is the key of its translation here: one file per
language, `<lang>.toml`, of lines like

```toml
"Delete space {space}?" = "要刪除空間 {space} 嗎？"
```

## Changing or adding a message

In Rust (`src/web.rs`, `src/map.rs`, the settings' help in `src/ops.rs`):

- `t("Activity")`: a message with nothing that changes;
- `tr!("Moved {chat} to {space}.", chat = id, space = name)`: one with
  parts that change. The values are HTML-escaped; give a value that is
  already HTML as `html name = value`;
- `trt!(…)`: the same for plain text (a flash message, a title);
- `nt("…")`: text kept in a table and translated where it is shown.

In `src/assets/app.js`: `t("Copied")`, `t("Remove {name}", { name: a })`.

The message must be a string literal right inside the call, so the tests
(and `tests/i18n/missing.py`) can find it. Keep each message a whole
sentence, inline markup and all, so a language can order it its own way:
`"Logs in as {login} ({tier}): {what}."`, not three pieces.

Then run

```sh
tests/i18n/missing.py zh-TW     # and each other language
```

It prints the messages that language lacks as TOML to fill in and paste
into `<lang>.toml`, and the ones no longer used, to delete.

## Rules the tests check

`cargo test` (`i18n::tests::every_language_has_every_message`) fails when a
language:

- lacks a message, or has one empty;
- keeps one the source no longer uses;
- has other `{parts}` than the English (each must appear, by name; their
  order is free);
- has other tags than the English (`<code>`, `<b>`, `<a href="…">` must be
  kept exactly, inside them translated);
- has a `"` the English does not (messages go into attributes: use the
  language's own quotes, 「」 “” « » „“).

Product and technical names stay as they are: blackthorn, hub, Claude,
Codex, Antigravity, Remote Control, root, sudo, SSH, tailnet, file paths and
commands.

## Adding a language

1. Add it to `LANGS` (code and its name in itself) and `SOURCES` in
   `src/i18n.rs`, and to `pick` for the browser's Accept-Language.
2. Copy `en`'s keys: `tests/i18n/missing.py <lang>` on an empty
   `<lang>.toml` lists them all.
3. Translate, until the tests pass.
