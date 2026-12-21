#!/usr/bin/env python3
"""Checks WCAG 2.1 contrast for every foreground the markup draws on each background it is drawn
on, in ui/theme.slint (the Arcade look has one theme; the light/dark columns read the same).

Text needs 4.5:1. Non-text parts people must see (focus rings, tick boxes, bar fills, the drive
bar against its track) need 3:1. Translucent colours are blended onto the background first.

Usage: python3 crates/spacebooster-ui-markup/tools/contrast.py   (exit status 1 on a failure)
"""
import pathlib
import re
import sys

THEME = pathlib.Path(__file__).resolve().parent.parent / "ui" / "theme.slint"

TEXT = 4.5
GRAPHIC = 3.0

SURFACES = ["bg", "sidebar", "surface", "card", "raised", "hover", "nav-active"]

CHECKS = [
    # Body text and secondary text on every surface.
    *[("text", s, TEXT) for s in SURFACES + ["accent-deep"]],
    *[("muted", s, TEXT) for s in SURFACES],
    ("strong", "nav-active", TEXT),
    # Accent-coloured text: the summary headline, breadcrumbs, selected choices, the recap icon.
    *[("accent-text", s, TEXT) for s in ["bg", "surface", "card", "accent-deep", "hover"]],
    ("on-accent", "accent", TEXT),
    ("on-accent", "accent-hover", TEXT),
    # Badges and chips: tone on its own deep background.
    ("ok", "ok-deep", TEXT),
    ("warn", "warn-deep", TEXT),
    ("bad", "bad-deep", TEXT),
    ("info", "info-deep", TEXT),
    ("text", "ok-deep", TEXT),
    # Warnings written straight on a card (a group's notice, a nearly full drive).
    ("warn", "card", TEXT),
    ("bad", "card", TEXT),
    ("bad", "surface", TEXT),
    # Space map labels on every tile colour.
    *[("tile-ink", f"tiles[{i}]", TEXT) for i in range(8)],
    # Non-text: focus ring, tick boxes, switches, bars.
    *[("focus", s, GRAPHIC) for s in SURFACES + ["accent-deep"]],
    *[("focus", f"tiles[{i}]", GRAPHIC) for i in range(8)],
    ("accent", "surface", GRAPHIC),
    ("accent", "card", GRAPHIC),
    ("muted", "surface", GRAPHIC),
    ("used", "track", GRAPHIC),
    ("used-low", "track", GRAPHIC),
    ("used", "card", GRAPHIC),
    ("used-low", "card", GRAPHIC),
    ("accent", "track", GRAPHIC),
    # Arcade: raised buttons, gold rewards, area stickers, the danger button.
    ("text", "button", TEXT),
    ("text", "button-hi", TEXT),
    ("gold-ink", "gold", TEXT),
    ("gold-ink", "gold-hi", TEXT),
    ("text", "bad-fill", 3.0),
    *[(f"tone-inks[{i}]", f"tones[{i}]", TEXT) for i in range(8)],
    ("gold", "card", GRAPHIC),
    ("free", "track", GRAPHIC),
    ("junk", "track", GRAPHIC),
    ("faint", "bg", GRAPHIC),
]


def parse():
    src = THEME.read_text()
    light, dark = {}, {}
    for m in re.finditer(r"property <color> ([\w-]+):\s*(?:dark\s*\?\s*(#[0-9A-Fa-f]+)\s*:\s*(#[0-9A-Fa-f]+)|(#[0-9A-Fa-f]+));", src):
        name, d, l, both = m.groups()
        dark[name], light[name] = (d, l) if d else (both, both)
    for key in ("tiles", "tones", "tone-inks"):
        m = re.search(rf"{key}: (?:dark\s*\?\s*\[([^\]]+)\]\s*:\s*)?\[([^\]]+)\]", src, re.S)
        if not m:
            continue
        ds, ls = (m.group(1) or m.group(2)).split(","), m.group(2).split(",")
        for i, (d, l) in enumerate(zip(ds, ls)):
            dark[f"{key}[{i}]"], light[f"{key}[{i}]"] = d.strip(), l.strip()
    return light, dark


def rgba(hex_):
    h = hex_.lstrip("#")
    if len(h) == 6:
        h += "FF"
    return [int(h[i:i + 2], 16) / 255 for i in (0, 2, 4, 6)]


def over(fg, bg):
    """`fg` blended onto the opaque `bg`."""
    f, b = rgba(fg), rgba(bg)
    a = f[3]
    return [f[i] * a + b[i] * (1 - a) for i in range(3)]


def luminance(rgb):
    def channel(c):
        return c / 12.92 if c <= 0.04045 else ((c + 0.055) / 1.055) ** 2.4
    r, g, b = (channel(c) for c in rgb)
    return 0.2126 * r + 0.7152 * g + 0.0722 * b


def ratio(fg, bg):
    back = rgba(bg)[:3]
    front = over(fg, bg)
    hi, lo = sorted([luminance(front), luminance(back)], reverse=True)
    return (hi + 0.05) / (lo + 0.05)


def main():
    light, dark = parse()
    failures = 0
    print(f"{'foreground':<12} {'background':<12} {'need':>5} {'light':>6} {'dark':>6}")
    for fg, bg, need in CHECKS:
        rl, rd = ratio(light[fg], light[bg]), ratio(dark[fg], dark[bg])
        bad = rl < need or rd < need
        failures += bad
        print(f"{fg:<12} {bg:<12} {need:>5} {rl:>6.2f} {rd:>6.2f}{'  FAIL' if bad else ''}")
    print(f"{len(CHECKS)} pairs, {failures} below their minimum")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
