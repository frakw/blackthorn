#!/usr/bin/env python3
"""What a language's catalog lacks, and what it keeps that is no longer used.

    tests/i18n/missing.py LANG          # TOML to fill in, then paste into src/i18n/LANG.toml
    tests/i18n/missing.py --list        # every message, in the order of the sources, as JSON

It reads the messages the way src/i18n.rs's tests do: the string right
after t(, tr!(, trt!(, nt( or t_dyn( in the Rust files, and after t( in app.js
and web/chat.jsx.
Standard library only (Python 3.11+ for tomllib).
"""
import json
import os
import sys
import tomllib

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
MARKED = [("src/web.rs", True), ("src/map.rs", True), ("src/ops.rs", True), ("src/assets/app.js", False),
          ("web/chat.jsx", False)]
# The parts web.rs and ops.rs are split into (src/web/*.rs, src/ops/*.rs).
for _d in ("src/web", "src/ops"):
    if os.path.isdir(os.path.join(ROOT, _d)):
        MARKED += [(f"{_d}/{_f}", True) for _f in sorted(os.listdir(os.path.join(ROOT, _d))) if _f.endswith(".rs")]


def literal(src, at, rust):
    rest = src[at:]
    if rust and (rest.startswith('r"') or rest.startswith("r#")):
        hashes = len(rest[1:]) - len(rest[1:].lstrip("#"))
        open_ = 1 + hashes + 1
        if rest[open_ - 1 : open_] != '"':
            return None
        close = '"' + "#" * hashes
        n = rest.find(close, open_)
        if n < 0:
            return None
        return rest[open_:n], at + n + len(close)
    if not rest.startswith('"'):
        return None
    out = []
    k = 1
    while k < len(rest):
        c = rest[k]
        if c == '"':
            return "".join(out), at + k + 1
        if c == "\\":
            k += 1
            e = rest[k]
            if e == "n":
                out.append("\n")
            elif e == "t":
                out.append("\t")
            elif e in "\\\"'":
                out.append(e)
            elif e == "\n" and rust:
                while k + 1 < len(rest) and rest[k + 1].isspace():
                    k += 1
            elif e == "u":
                if rust:
                    end = rest.index("}", k)
                    out.append(chr(int(rest[k + 2 : end], 16)))
                    k = end
                else:
                    out.append(chr(int(rest[k + 1 : k + 5], 16)))
                    k += 4
            else:
                out.append("\\" + e)
        else:
            out.append(c)
        k += 1
    return None


def marked(src, rust):
    marks = ["t(", "tr!(", "trt!(", "nt(", "t_dyn("] if rust else ["t("]
    out = []
    i = 0
    while i < len(src):
        m = next((m for m in marks if src.startswith(m, i)), None)
        if m is None:
            i += 1
            continue
        before = src[i - 1] if i > 0 else ""
        word = before.isascii() and (before.isalnum() or before in "_.")
        define = src[:i].endswith("fn ") or src[:i].endswith("function ")
        j = i + len(m)
        i += 1
        if word or define:
            continue
        while j < len(src) and src[j] in " \t\r\n":
            j += 1
        got = literal(src, j, rust)
        if got:
            out.append(got[0])
            i = got[1]
    return out


def messages():
    seen = {}
    for path, rust in MARKED:
        with open(os.path.join(ROOT, path), encoding="utf-8") as f:
            for m in marked(f.read(), rust):
                seen.setdefault(m, path)
    return seen


def main():
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    all_ = messages()
    if sys.argv[1] == "--list":
        json.dump(list(all_), sys.stdout, ensure_ascii=False, indent=1)
        print()
        return
    lang = sys.argv[1]
    with open(os.path.join(ROOT, "src/i18n", lang + ".toml"), "rb") as f:
        have = tomllib.load(f)
    missing = [m for m in all_ if not have.get(m, "").strip()]
    unused = [k for k in have if k not in all_]
    if missing:
        print(f"# {len(missing)} missing in {lang}: translate each, then paste into src/i18n/{lang}.toml")
        for m in missing:
            print(f"{json.dumps(m, ensure_ascii=False)} = \"\"  # {all_[m]}")
    if unused:
        print(f"\n# {len(unused)} no longer used: remove from src/i18n/{lang}.toml")
        for k in unused:
            print(f"# {json.dumps(k, ensure_ascii=False)}")
    if not missing and not unused:
        print(f"# {lang} is complete")


if __name__ == "__main__":
    main()
