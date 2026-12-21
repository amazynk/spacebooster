#!/usr/bin/env python3
"""Builds translations/spacebooster-ui-markup.pot from three sources, then merges it into every
language's catalog (with msgmerge, when installed):

- the markup: every @tr("…") and @tr("…" | "…" % n) in ui/**/*.slint;
- the app's Rust: tr!("…"), trn!("…", "…", n) and trc!("context", "…") in spacebooster-ui/src;
- the engine: each (id, English) pair of the table in spacebooster-core/src/find/msg.rs, as
  msgctxt = the Fluent-compatible id, msgid = the English text. The app looks engine messages
  up by both, so a changed English text shows up as an untranslated (fuzzy) entry.

Usage: python3 crates/spacebooster-ui-markup/tools/extract.py
"""
import pathlib
import re
import shutil
import subprocess
import sys

HERE = pathlib.Path(__file__).resolve().parent
CRATE = HERE.parent
REPO = CRATE.parent.parent
POT = CRATE / "translations" / "spacebooster-ui-markup.pot"
LANGUAGES = ["de", "es", "fr", "nl"]

QUOTED = r'"((?:[^"\\]|\\.)*)"'
MARKUP = re.compile(r"@tr\(\s*" + QUOTED + r"(?:\s*\|\s*" + QUOTED + r"\s*%)?")
RUST_ONE = re.compile(r"\btr!\(\s*" + QUOTED)
RUST_PLURAL = re.compile(r"\btrn!\(\s*" + QUOTED + r"\s*,\s*" + QUOTED)
RUST_CONTEXT = re.compile(r"\btrc!\(\s*" + QUOTED + r"\s*,\s*" + QUOTED)
ENGINE_ROW = re.compile(r"\(\s*\"([a-z0-9-]+)\"\s*,\s*" + QUOTED + r"\s*,?\s*\)", re.S)


def unescape(text):
    return re.sub(r"\\(.)", lambda m: {"n": "\n", "t": "\t"}.get(m.group(1), m.group(1)), text)


def quote(text):
    return '"' + text.replace("\\", "\\\\").replace('"', '\\"').replace("\n", "\\n") + '"'


class Entries:
    def __init__(self):
        self.order = []
        self.by_key = {}

    def add(self, context, msgid, plural, where):
        key = (context, msgid)
        if key not in self.by_key:
            self.by_key[key] = {"plural": plural, "refs": [], "comment": None}
            self.order.append(key)
        entry = self.by_key[key]
        entry["plural"] = entry["plural"] or plural
        if where not in entry["refs"]:
            entry["refs"].append(where)
        return entry


def line_of(text, offset):
    return text.count("\n", 0, offset) + 1


def collect():
    entries = Entries()
    for path in sorted((CRATE / "ui").rglob("*.slint")):
        text = path.read_text()
        for m in MARKUP.finditer(text):
            msgid, plural = m.group(1), m.group(2)
            entries.add(None, unescape(msgid), plural and unescape(plural),
                        f"{path.relative_to(REPO)}:{line_of(text, m.start())}")
    for path in sorted((REPO / "crates" / "spacebooster-ui" / "src").rglob("*.rs")):
        if path.name == "i18n.rs":
            continue
        text = path.read_text()
        found = [(m.start(), None, m.group(1), None) for m in RUST_ONE.finditer(text)]
        found += [(m.start(), None, m.group(1), m.group(2)) for m in RUST_PLURAL.finditer(text)]
        found += [(m.start(), m.group(1), m.group(2), None) for m in RUST_CONTEXT.finditer(text)]
        for start, context, msgid, plural in sorted(found, key=lambda f: f[0]):
            entries.add(context, unescape(msgid), plural and unescape(plural),
                        f"{path.relative_to(REPO)}:{line_of(text, start)}")
    msg_rs = REPO / "crates" / "spacebooster-core" / "src" / "find" / "msg.rs"
    text = msg_rs.read_text()
    table = text[text.index("const EN:"):]
    table = table[:table.index("\n];")]
    for m in ENGINE_ROW.finditer(table):
        msgid, english = m.group(1), unescape(m.group(2))
        entry = entries.add(msgid, english, None, f"{msg_rs.relative_to(REPO)}")
        entry["comment"] = "Engine message. Keep each {name} placeholder exactly as it is."
    return entries


def write(entries):
    out = [
        "# Spacebooster's app: the markup, the Rust side and the engine's messages.",
        "# See crates/spacebooster-ui-markup/TRANSLATING.md.",
        'msgid ""',
        'msgstr ""',
        '"Project-Id-Version: spacebooster\\n"',
        '"Language-Team: none\\n"',
        '"MIME-Version: 1.0\\n"',
        '"Content-Type: text/plain; charset=UTF-8\\n"',
        '"Content-Transfer-Encoding: 8bit\\n"',
        '"Plural-Forms: nplurals=2; plural=(n != 1);\\n"',
        "",
    ]
    for key in entries.order:
        context, msgid = key
        e = entries.by_key[key]
        if e["comment"]:
            out.append("#. " + e["comment"])
        out.append("#: " + " ".join(e["refs"]))
        if context is not None:
            out.append("msgctxt " + quote(context))
        out.append("msgid " + quote(msgid))
        if e["plural"]:
            out.append("msgid_plural " + quote(e["plural"]))
            out.append('msgstr[0] ""')
            out.append('msgstr[1] ""')
        else:
            out.append('msgstr ""')
        out.append("")
    POT.parent.mkdir(parents=True, exist_ok=True)
    POT.write_text("\n".join(out))


def merge():
    for code in LANGUAGES:
        po = CRATE / "translations" / code / "LC_MESSAGES" / "spacebooster-ui-markup.po"
        if not po.exists():
            po.parent.mkdir(parents=True, exist_ok=True)
            header = POT.read_text().replace('"Language-Team: none\\n"',
                                             f'"Language-Team: none\\n"\n"Language: {code}\\n"', 1)
            po.write_text(header)
            continue
        if not shutil.which("msgmerge"):
            print("msgmerge not found: catalogs not merged", file=sys.stderr)
            return
        subprocess.run(["msgmerge", "--quiet", "--update", "--backup=none", "--no-fuzzy-matching",
                        "--no-wrap", str(po), str(POT)], check=True)
        subprocess.run(["msgattrib", "--no-obsolete", "--no-wrap", "-o", str(po), str(po)], check=True)


def main():
    entries = collect()
    write(entries)
    print(f"{len(entries.order)} messages -> {POT.relative_to(REPO)}")
    merge()


if __name__ == "__main__":
    main()
