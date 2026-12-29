#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

"""Makes the icons of Warble Dev from those of Warble, with black and white swapped, so that the two can be told apart
side by side. It needs Pillow: `pip install pillow`.
"""

from pathlib import Path

from PIL import Image, ImageChops

HERE = Path(__file__).resolve().parent
# The black of the tile.
INK = 0x0D


def swap(picture):
    *colors, alpha = picture.convert("RGBA").split()
    return Image.merge("RGBA", [ImageChops.invert(c).point(lambda v: max(v, INK)) for c in colors] + [alpha])


def main():
    to = HERE / "dev"
    to.mkdir(exist_ok=True)
    for name in ["warble-256.png", "tray-32.png"]:
        swap(Image.open(HERE / name)).save(to / name)

    ico = Image.open(HERE / "warble.ico")
    sizes = sorted(ico.info["sizes"])
    each = [swap(ico.ico.getimage(s)) for s in sizes]
    each[-1].save(to / "warble.ico", sizes=sizes, append_images=each[:-1])

    icns = Image.open(HERE / "warble.icns")
    each = [swap(icns.icns.getimage(s)) for s in icns.info["sizes"]]
    largest = max(each, key=lambda p: p.width)
    largest.save(to / "warble.icns", append_images=each)

    for file in sorted(HERE.glob("hicolor/*/apps/warble.png")):
        out = to / file.relative_to(HERE).with_name("warble-dev.png")
        out.parent.mkdir(parents=True, exist_ok=True)
        swap(Image.open(file)).save(out)


if __name__ == "__main__":
    main()
