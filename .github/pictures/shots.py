#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

"""Takes the screenshots of the README and the website, in the light and the dark look.

They come from the app itself, with made-up people in it: `cargo build -p warble --features demo --bin pictures`, then
run this from anywhere. It needs Pillow: `pip install pillow`.
"""

import os
import subprocess
import sys
import tempfile
from pathlib import Path

from PIL import Image, ImageDraw

HERE = Path(__file__).resolve().parent
APP = HERE.parent.parent / "target/debug" / ("pictures.exe" if os.name == "nt" else "pictures")
MOVING = ["voice", "bots"]
STILL = ["streams", "chat"]
LEFT = ["voice", "chat"]
# Pictures a second in the app, and how many of them are kept.
RATE = 15
# GitHub has no round corners and no way to put a gap between two pictures, so the pictures bring their own. The big one
# shows at 830 pixels there, and the small ones, which stand in pairs, at 405.
BIG, SMALL = 2400 / 830, 800 / 405
ROUND, GAP = 10, 20


def take(folder, dark, *names, **env):
    look = {"DARK": "1"} if dark else {}
    subprocess.run([APP, folder, *names], env={**os.environ, **look, **env}, check=True)


def cut(size, by, inside=0):
    """What a picture with round corners covers."""
    fine = 4
    mask = Image.new("L", (size[0] * fine, size[1] * fine))
    edge = inside * by * fine
    box = [edge, edge, mask.width - 1 - edge, mask.height - 1 - edge]
    ImageDraw.Draw(mask).rounded_rectangle(box, (ROUND - inside) * by * fine, fill=255)
    return mask.resize(size, Image.Resampling.LANCZOS)


def framed(p, line):
    """The big picture, with a thin line around it."""
    out = Image.new("RGB", p.size, line)
    out.paste(p.convert("RGB"), (0, 0), cut(p.size, BIG, 1))
    out.putalpha(cut(p.size, BIG))
    return out


def tile(p, left):
    """One of a pair, with half of the gap between them."""
    half, p = round(GAP / 2 * SMALL), p.convert("RGB")
    at, size = (0 if left else half, 0), (p.width + half, p.height)
    # What can't be seen has the color of the corners too, or a dark edge would show around them.
    out, mask = Image.new("RGB", size, p.getpixel((0, 0))), Image.new("L", size)
    out.paste(p, at)
    mask.paste(cut(p.size, SMALL), at)
    out.putalpha(mask)
    return out


def film(folder, name, to):
    """Joins pictures that are the same, so that the file stays small."""
    frames, times = [], []
    for f in sorted(folder.glob(f"{name}-[0-9]*.png")):
        p = tile(Image.open(f), name in LEFT)
        if frames and p.tobytes() == frames[-1].tobytes():
            times[-1] += 1
        else:
            frames.append(p)
            times.append(1)
    long = [round(t * 1000 / RATE) for t in times]
    frames[0].save(to, save_all=True, append_images=frames[1:], duration=long, loop=0, quality=80, method=6)


def main():
    if not APP.exists():
        sys.exit("Build it first: cargo build -p warble --features demo --bin pictures")
    with tempfile.TemporaryDirectory() as t:
        for dark in [False, True]:
            end = "-dark.webp" if dark else ".webp"
            folder = Path(t, "dark" if dark else "light")
            take(folder, dark, "watch", SIZE="1200x750", SCALE="2")
            take(folder, dark, *MOVING, *STILL)
            room = framed(Image.open(folder / "watch.png"), "#3d444d" if dark else "#d1d9e0")
            room.save(HERE / f"room{end}", quality=86, method=6)
            for name in STILL + MOVING:
                to = f"{name}-still{end}" if name in MOVING else name + end
                tile(Image.open(folder / f"{name}-still.png"), name in LEFT).save(HERE / to, quality=88, method=6)
            for name in MOVING:
                film(folder, name, HERE / (name + end))
        take(folder, False, "preview")
        Image.open(folder / "preview-still.png").convert("RGB").save(HERE / "preview.png")


if __name__ == "__main__":
    main()
