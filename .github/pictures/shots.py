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

from PIL import Image

HERE = Path(__file__).resolve().parent
APP = HERE.parent.parent / "target/debug" / ("pictures.exe" if os.name == "nt" else "pictures")
MOVING = ["voice", "bots"]
STILL = ["streams", "chat"]
# Pictures a second in the app, and how many of them are kept.
RATE = 15


def take(folder, dark, *names, **env):
    look = {"DARK": "1"} if dark else {}
    subprocess.run([APP, folder, *names], env={**os.environ, **look, **env}, check=True)


def film(folder, name, to):
    """Joins pictures that are the same, so that the file stays small."""
    frames, times = [], []
    for f in sorted(folder.glob(f"{name}-[0-9]*.png")):
        p = Image.open(f).convert("RGB")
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
            Image.open(folder / "watch.png").convert("RGB").save(HERE / f"room{end}", quality=86, method=6)
            for name in STILL + MOVING:
                to = f"{name}-still{end}" if name in MOVING else name + end
                Image.open(folder / f"{name}-still.png").convert("RGB").save(HERE / to, quality=88, method=6)
            for name in MOVING:
                film(folder, name, HERE / (name + end))
        take(folder, False, "preview")
        Image.open(folder / "preview-still.png").convert("RGB").save(HERE / "preview.png")


if __name__ == "__main__":
    main()
