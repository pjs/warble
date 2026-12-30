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

# Those that begin with `page` are GitHub's own.
LOOKS = {
    "": dict(
        ink="#0d0d0d",
        on="#fff",
        soft="#c9c7c0",
        text="#52514e",
        line="#0b0b0b1f",
        good="#3f8f3a",
        node="#fff",
        card="#fbfbf9",
        page="#fff",
        page_ink="#1f2328",
        page_text="#59636e",
    ),
    "-dark": dict(
        ink="#f3f1ea",
        on="#1b1a19",
        soft="#5b5952",
        text="#c0bdb3",
        line="#f3f1ea29",
        good="#6cb564",
        node="#0d1117",
        card="#161b22",
        page="#0d1117",
        page_ink="#f0f6fc",
        page_text="#9198a1",
    ),
}

# A README on GitHub is this wide on a computer, and about this wide on a phone, where a picture of its own is shown.
WIDE, NARROW = 830, 360

STEPS = [
    ("Make a room", "Install Warble, pick a name for yourself and create a room."),
    ("Send the link", "Drop the invite in any chat. It opens Warble, or shows where to get it."),
    ("Press Join", "You’re in the room’s voice, with echo and background noise cleaned up."),
]
WAYS = [
    (["Alice", "Bob"], "1. Straight to each other", "What Warble tries first, at home or across the internet."),
    (
        ["Alice", "Carol", "Bob"],
        "2. Through a friend",
        "If two routers won’t connect, someone else in the room passes it along.",
    ),
    (
        ["Alice", "Relay", "Bob"],
        "3. Through a relay",
        "The last resort. A public relay carries it and can’t read any of it.",
    ),
]
# What stands under the pictures of each pair.
FEATURES = {
    "talk": [
        (
            "Voice chat",
            "Low-latency voice you can hop in and out of. Split off into a side room when a few of you queue up.",
        ),
        (
            "Screen sharing",
            "Share a game or your whole screen, with sound, at 1080p and 60 fps or higher. Pop a friend’s out over"
            " your game.",
        ),
    ],
    "write": [
        (
            "Text chat",
            "Pictures, files of any size, replies, reactions and search. It’s all still there next week.",
        ),
        ("Bots", "Polls, dice rolls, music, or something only your group would want. They run on your own PC."),
    ],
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
    height = f"{height:g}"
    size = f'width="{width}" height="{height}" viewBox="0 0 {width} {height}"'
    return f'<svg xmlns="http://www.w3.org/2000/svg" {size}{says}>{body}</svg>\n'


class Letters:
    """Draws words with one weight of one of Warble's fonts."""

    def __init__(self, name, file, **axes):
        from fontTools.ttLib import TTFont
        from fontTools.varLib.instancer import instantiateVariableFont

        self.font = TTFont(FONTS / file)
        if axes:
            self.font = instantiateVariableFont(self.font, axes)
        self.glyphs = self.font.getGlyphSet()
        self.names = self.font.getBestCmap()
        self.em = self.font["head"].unitsPerEm
        self.name, self.used = name, set()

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

    def lines(self, words, size, room):
        """Breaks words into lines that fit."""
        out = [""]
        for w in words.split():
            longer = f"{out[-1]} {w}".strip()
            if self.width(longer, size) <= room:
                out[-1] = longer
            else:
                out.append(w)
        # A word alone at the end gets company.
        if len(out) > 1 and " " not in out[-1] and out[-2].count(" ") > 1:
            rest, last = out[-2].rsplit(" ", 1)
            if self.width(f"{last} {out[-1]}", size) <= room:
                out[-2:] = [rest, f"{last} {out[-1]}"]
        return out

    def write(self, words, x, y, size, high, room, fill):
        """Draws lines of words from `y` down. Gives back where they end."""
        out, by = "", size / self.em
        for line in self.lines(words, size, room):
            # Where a browser would put the letters in a line this high.
            out += f'<g fill="{fill}" transform="translate({x:g} {y + high / 2 + size * 0.34:g}) scale({by:g} {-by:g})">'
            at = 0
            for c in map(ord, line):
                if c != 32:
                    out += f'<use href="#{self.name}{c}" x="{at:g}"/>'
                    self.used.add(c)
                at += self.glyphs[self.names[c]].width
            out += "</g>"
            y += high
        return out, y

    def shapes(self):
        """The letters that were written since the last time, each of them once."""
        from fontTools.pens.svgPathPen import SVGPathPen

        out = ""
        for c in sorted(self.used):
            pen = SVGPathPen(self.glyphs, ntos=lambda n: f"{n:.0f}")
            self.glyphs[self.names[c]].draw(pen)
            out += f'<path id="{self.name}{c}" d="{pen.getCommands()}"/>'
        self.used = set()
        return out


def title(look, serif):
    mark = f'<path transform="translate(24 -12) scale(2)" d="{MARK}" stroke="{look["ink"]}" stroke-width="3" {LINES}/>'
    return svg(176, 176, mark + serif.draw("Warble", 88, 160, 48, look["ink"], -0.72, middle=True), "Warble")


def button(look, name, needs, bold, plain):
    icon = f'<g transform="translate(18 19) scale(.9167)" stroke="{look["on"]}" stroke-width="1.75" {LINES}>{DOWNLOAD}</g>'
    words = bold.draw(name, 52, 28, 17, look["on"]) + plain.draw(needs, 52, 45, 13, look["soft"])
    box = f'<rect width="204" height="60" rx="10" fill="{look["ink"]}"/>'
    # GitHub has no gaps between pictures, so each brings its own.
    return svg(216, 72, f'<g transform="translate(6 6)">{box}{icon}{words}</g>', f"Download for {name}")


def way(look, stops, wide, plain):
    """Two friends, what is between them, and something on its way."""
    body, dots = "", ""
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
            body += f'<g transform="translate({x - 22:g} 0) scale(1.1)" clip-path="url(#face)">{FACES[who]}</g>'
        body += plain.draw(who, x, 62, 13, look["text"], middle=True)
    return body + dots


def written(width, height, body, *letters):
    return svg(width, height, "<defs>" + "".join(a.shapes() for a in letters) + "</defs>" + body)


def ways(look, phone, bold, plain):
    """The three ways to connect, beside each other or one below the other."""
    gap, side = 12, 18
    wide = NARROW if phone else (WIDE - 2 * gap) / 3
    inside = wide - 2 * side
    cards, high = [], []
    for stops, name, words in WAYS:
        text, y = bold.write(name, side, 104, 16, 22, inside, look["ink"])
        more, y = plain.write(words, side, y + 4, 14, 20, inside, look["text"])
        cards.append(f'<g transform="translate({side} 20)">{way(look, stops, inside, plain)}</g>{text}{more}')
        high.append(y + 18)
    if not phone:
        high = [max(high)] * 3
    body, x, y = "", 0, 0
    for card, h in zip(cards, high):
        box = f'<rect x=".5" y=".5" width="{wide - 1:.2f}" height="{h - 1:g}" rx="11.5"'
        body += f'<g transform="translate({x:.2f} {y:g})">{box} fill="{look["card"]}" stroke="{look["line"]}"/>{card}</g>'
        if phone:
            y += h + gap
        else:
            x += wide + gap
    style = (
        "<style>.dot{opacity:0;animation:go 2.2s cubic-bezier(.45,.05,.55,.95) infinite}"
        "@keyframes go{0%{transform:none;opacity:0}8%,42%{opacity:1}50%,to{transform:translateX(var(--far));opacity:0}}"
        "@media(prefers-reduced-motion:reduce){.dot{animation:none}}</style>"
        '<clipPath id="face"><circle cx="20" cy="20" r="20"/></clipPath>'
    )
    return written(NARROW if phone else WIDE, sum(high) + 2 * gap if phone else high[0], style + body, bold, plain)


def steps(look, phone, serif, bold, plain):
    """How to begin, in three steps."""
    gap = 24
    wide = NARROW if phone else (WIDE - 2 * gap) / 3
    # On a phone the number stands beside the words.
    left = 44 if phone else 0
    body, end = "", 0
    for i, (name, words) in enumerate(STEPS):
        x, y = (left, end) if phone else (i * (wide + gap), 0)
        body += serif.draw(str(i + 1), x - left, y + 29, 32, look["page_text"])
        text, y = bold.write(name, x, y + (6 if phone else 44), 17 if phone else 16, 24, wide - left, look["page_ink"])
        more, y = plain.write(words, x, y + 4, 16 if phone else 15, 22, wide - left, look["page_text"])
        body += text + more
        end = y + 20 if phone else max(end, y)
    if phone:
        end -= 20
    return written(NARROW if phone else WIDE, end + 4, body, bold, plain)


def features(look, phone, pair, bold, plain):
    """What stands under two pictures that stand beside each other."""
    wide = NARROW if phone else WIDE
    gap = 8.8 if phone else 20
    body, end = "", 0
    for i, (name, words) in enumerate(pair):
        x = i * (wide + gap) / 2
        text, y = bold.write(name, x, 4, 16, 24, (wide - gap) / 2, look["page_ink"])
        more, y = plain.write(words, x, y + 2, 14 if phone else 15, 19 if phone else 22, (wide - gap) / 2, look["page_text"])
        body += text + more
        end = max(end, y)
    return written(wide, end + 4, body, bold, plain)


def both(light, dark):
    """One picture for both looks, which picks its own. GitHub can't choose by size and look at the same time."""
    sets = []

    def one(a, b):
        l, d = a.group(), b.group()
        if l == d:
            return l
        pairs = list(zip(re.findall(r' (fill|stroke)="([^"]*)"', l), re.findall(r' (fill|stroke)="([^"]*)"', d)))
        new = tuple((what, x, y) for (what, x), (_, y) in pairs if x != y)
        if new not in sets:
            sets.append(new)
        for what, x, _ in new:
            l = l.replace(f' {what}="{x}"', "")
        name = f"c{sets.index(new)}"
        if ' class="' in l:
            return l.replace(' class="', f' class="{name} ', 1)
        tag = re.match(r"<\w+", l).group()
        return f'{tag} class="{name}"{l[len(tag):]}'

    tags = zip(re.finditer(r"<[^>]*>", light), re.finditer(r"<[^>]*>", dark), strict=True)
    out, at = "", 0
    for a, b in tags:
        out += light[at : a.start()] + one(a, b)
        at = a.end()
    out += light[at:]

    def rules(which):
        return "".join(
            f".c{i}{{{';'.join(f'{x[0]}:{x[which]}' for x in one)}}}" for i, one in enumerate(sets)
        )

    style = f"<style>{rules(1)}@media(prefers-color-scheme:dark){{{rules(2)}}}</style>"
    return out.replace("<defs>", style + "<defs>", 1)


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
    serif = Letters("s", "WarbleSerif.ttf", wght=500)
    plain, bold = Letters("p", "HankenGrotesk.ttf", wght=400), Letters("b", "HankenGrotesk.ttf", wght=600)
    files = badges()
    drawn = {
        "steps": lambda look, phone: steps(look, phone, serif, bold, plain),
        "ways": lambda look, phone: ways(look, phone, bold, plain),
    }
    for name, pair in FEATURES.items():
        drawn[name] = lambda look, phone, pair=pair: features(look, phone, pair, bold, plain)
    for end, look in LOOKS.items():
        files[f"title{end}.svg"] = title(look, serif)
        for name, needs in [("Windows", "11 25H2 or later"), ("macOS", "26 or later, M1 or newer"), ("Linux", "AppImage or .deb")]:
            files[f"{name.lower()}{end}.svg"] = button(look, name, needs, bold, plain)
        for name, make in drawn.items():
            files[f"{name}{end}.svg"] = make(look, False)
    for name, make in drawn.items():
        files[f"{name}-phone.svg"] = both(*(make(look, True) for look in LOOKS.values()))
    for name, text in files.items():
        (HERE / name).write_text(text)


main()
