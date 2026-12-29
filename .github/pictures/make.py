#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

"""Draws the pictures of the README that aren't screenshots.

GitHub shows a README without its own fonts and styles, so whatever needs them is a picture. The letters are drawn as
shapes, which needs fontTools: `pip install fonttools`, then run this from anywhere.

The version badge follows Cargo.toml. `make.py --check` fails if a badge says something else than that.
"""

import re
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
FONTS = ROOT / "crates/warble-ui/fonts"

MARK = (
    "M5 10V31M9.5 22.79V35.54M14 32.33V43.33M18.5 39.5V53.5M23 34.67V45.67M27.5 27.71V39.96M32 18V37"
    "M36.5 27.71V39.96M41 34.67V45.67M45.5 39.5V53.5M50 32.33V43.33M54.5 22.79V35.54M59 10V31"
)
DOWNLOAD = '<path d="M12 15V3M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4M7 10l5 5 5-5"/>'
LOCK = '<rect width="18" height="11" x="3" y="11" rx="2"/><path d="M7 11V7a5 5 0 0 1 10 0v4"/>'
LINES = 'fill="none" stroke-linecap="round" stroke-linejoin="round"'

LOOKS = {
    "": dict(ink="#0d0d0d", on="#fff", soft="#c9c7c0", text="#52514e", line="#0b0b0b1f", good="#3f8f3a", node="#fff"),
    "-dark": dict(
        ink="#f3f1ea", on="#1b1a19", soft="#5b5952", text="#c0bdb3", line="#f3f1ea29", good="#6cb564", node="#0d1117"
    ),
}

FACES = {
    "Alice": '<rect width="40" height="40" fill="#D8D8F0"/><circle cx="17.5" cy="22.5" r="11" fill="#54569A"/>'
    '<circle cx="30" cy="11.5" r="4" fill="#9496CF"/>',
    "Bob": '<rect width="40" height="40" fill="#F5D9E0"/><path d="M7 22.5a13 13 0 0 1 26 0z" fill="#BE5A7B"/>'
    '<path d="M16 22.5h8v6.5a4 4 0 0 1-8 0z" fill="#E19DB1"/>',
    "Carol": '<rect width="40" height="40" fill="#D3E3DB"/><circle cx="32" cy="40" r="18" fill="#93B8A8"/>'
    '<circle cx="11" cy="42" r="22" fill="#4F7F6E"/>',
}


def version():
    return re.search(r'^version = "(.+)"', (ROOT / "Cargo.toml").read_text(), re.M)[1]


def svg(width, height, body, label=""):
    says = f' role="img" aria-label="{label}"' if label else ""
    size = f'width="{width}" height="{height}" viewBox="0 0 {width} {height}"'
    return f'<svg xmlns="http://www.w3.org/2000/svg" {size}{says}>{body}</svg>\n'


class Letters:
    """Draws words with one weight of one of Warble's fonts."""

    def __init__(self, file, **axes):
        from fontTools.ttLib import TTFont
        from fontTools.varLib.instancer import instantiateVariableFont

        self.font = TTFont(FONTS / file)
        if axes:
            self.font = instantiateVariableFont(self.font, axes)
        self.glyphs = self.font.getGlyphSet()
        self.names = self.font.getBestCmap()
        self.em = self.font["head"].unitsPerEm

    def width(self, words, size, space=0.0):
        return sum(self.glyphs[self.names[ord(c)]].width * size / self.em + space for c in words)

    def draw(self, words, x, y, size, fill, space=0.0, middle=False):
        from fontTools.pens.svgPathPen import SVGPathPen
        from fontTools.pens.transformPen import TransformPen

        if middle:
            x -= self.width(words, size, space) / 2
        pen = SVGPathPen(self.glyphs, ntos=lambda n: f"{n:.2f}".rstrip("0").rstrip("."))
        by = size / self.em
        for c in words:
            glyph = self.glyphs[self.names[ord(c)]]
            glyph.draw(TransformPen(pen, (by, 0, 0, -by, x, y)))
            x += glyph.width * by + space
        return f'<path fill="{fill}" d="{pen.getCommands()}"/>'


def title(look, serif):
    mark = f'<path transform="translate(24 -12) scale(2)" d="{MARK}" stroke="{look["ink"]}" stroke-width="3" {LINES}/>'
    return svg(176, 176, mark + serif.draw("Warble", 88, 160, 48, look["ink"], -0.72, middle=True), "Warble")


def button(look, name, needs, bold, plain):
    icon = f'<g transform="translate(18 19) scale(.9167)" stroke="{look["on"]}" stroke-width="1.75" {LINES}>{DOWNLOAD}</g>'
    words = bold.draw(name, 52, 28, 17, look["on"]) + plain.draw(needs, 52, 45, 13, look["soft"])
    box = f'<rect width="204" height="60" rx="10" fill="{look["ink"]}"/>'
    return svg(204, 60, box + icon + words, f"Download for {name}")


def way(look, stops, plain):
    """Two friends, what is between them, and something on its way."""
    wide, body, dots = 264, "", ""
    at = [24 + i * (wide - 48) / (len(stops) - 1) for i in range(len(stops))]
    relay = "Relay" in stops
    color = look["text"] if relay else look["good"]
    for i, (a, b) in enumerate(zip(at, at[1:])):
        dash = ' stroke-dasharray="5 4" opacity=".75"' if relay else ""
        body += f'<path d="M{a + 24:g} 22H{b - 24:g}" stroke="{color}" stroke-width="2"{dash}/>'
        dots += (
            f'<circle class="dot" style="--far:{b - a - 56:g}px;animation-delay:{i * 0.9:g}s"'
            f' cx="{a + 28:g}" cy="22" r="4" fill="{color}"/>'
        )
    for x, who in zip(at, stops):
        if who == "Relay":
            body += (
                f'<rect x="{x - 21.25:g}" y=".75" width="42.5" height="42.5" rx="10" fill="{look["node"]}"'
                f' stroke="{look["line"]}" stroke-width="1.5"/>'
                f'<g transform="translate({x - 10.5:g} 11.5) scale(.875)" stroke="{look["text"]}" stroke-width="1.75"'
                f" {LINES}>{LOCK}</g>"
            )
        else:
            body += (
                f'<g transform="translate({x - 22:g} 0) scale(1.1)"><clipPath id="{who}"><circle cx="20" cy="20" r="20"/>'
                f'</clipPath><g clip-path="url(#{who})">{FACES[who]}</g></g>'
            )
        body += plain.draw(who, x, 62, 13, look["text"], middle=True)
    style = (
        "<style>.dot{opacity:0;animation:go 2.2s cubic-bezier(.45,.05,.55,.95) infinite}"
        "@keyframes go{0%{transform:none;opacity:0}8%,42%{opacity:1}50%,to{transform:translateX(var(--far));opacity:0}}"
        "@media(prefers-reduced-motion:reduce){.dot{animation:none}}</style>"
    )
    return svg(wide, 68, style + body + dots, " to ".join(stops))


def badge(name, value):
    # The same letters as in the badge that GitHub draws, whose widths are close to these.
    def wide(words):
        return round(sum(3.9 if c in "il.-, " else 6.9 for c in words)) + 14

    a, b = wide(name), wide(value)
    words = 'font-family="Verdana,DejaVu Sans,sans-serif" font-size="11" fill="#fff" text-anchor="middle"'
    return svg(
        a + b,
        20,
        f'<clipPath id="r"><rect width="{a + b}" height="20" rx="4"/></clipPath><g clip-path="url(#r)">'
        f'<path fill="#33322f" d="M0 0h{a}v20H0z"/><path fill="#6b6a63" d="M{a} 0h{b}v20H{a}z"/></g>'
        f'<g {words}><text x="{a / 2:g}" y="14">{name}</text><text x="{a + b / 2:g}" y="14">{value}</text></g>',
        f"{name}: {value}",
    )


def badges():
    v = version()
    return {
        "release.svg": badge("release", f"v{v}" + (" beta" if v.startswith("0.") else "")),
        "license.svg": badge("license", "GPL-3.0-or-later"),
    }


def main():
    if "--check" in sys.argv:
        for name, new in badges().items():
            if (HERE / name).read_text() != new:
                sys.exit(f"{name} is out of date. Run .github/pictures/make.py")
        return
    serif = Letters("WarbleSerif.ttf", wght=500)
    plain, bold = Letters("HankenGrotesk.ttf", wght=400), Letters("HankenGrotesk.ttf", wght=600)
    files = badges()
    for end, look in LOOKS.items():
        files[f"title{end}.svg"] = title(look, serif)
        for name, needs in [("Windows", "11 or later"), ("macOS", "15 or later"), ("Linux", "AppImage or .deb")]:
            files[f"{name.lower()}{end}.svg"] = button(look, name, needs, bold, plain)
        files[f"direct{end}.svg"] = way(look, ["Alice", "Bob"], plain)
        files[f"friend{end}.svg"] = way(look, ["Alice", "Carol", "Bob"], plain)
        files[f"relay{end}.svg"] = way(look, ["Alice", "Relay", "Bob"], plain)
    for name, text in files.items():
        (HERE / name).write_text(text)


main()
