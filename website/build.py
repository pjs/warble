#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

"""Puts the website together: `python3 website/build.py <folder>`.

The pages are plain files in this folder. The fonts come from the app and the pictures from the README, so that there is
one copy of each. It fails if a page offers another version than the one in Cargo.toml, or loads something from another
site.
"""

import re
import shutil
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
FONTS = ["HankenGrotesk.ttf", "HankenGrotesk-OFL.txt", "WarbleSerif.ttf", "WarbleSerif-OFL.txt"]
PICTURES = ["room.webp", "room-dark.webp", "preview.png"]


def wrong(page, version):
    text = page.read_text()
    for found in set(re.findall(r"releases/download/v([^/]+)/", text)):
        if found != version:
            yield f"offers {found}, but this is {version}"
    for name in re.findall(r"releases/download/v[^/]+/([^\"]+)", text):
        # An AppImage keeps its name when it updates itself, so that has no version.
        if version not in name and not name.endswith(".AppImage"):
            yield f"offers {name}, which isn't from {version}"
    if "Content-Security-Policy" not in text:
        yield "doesn't say what it may load"
    # The policy forbids all of these, so they would silently do nothing.
    for bad in re.findall(r"<script(?! src=)[^>]*>|<style|\sstyle=|\son[a-z]+=", text):
        yield f"has {bad.strip()} in it"
    for link in re.findall(r"(?:href|src|srcset)=\"([^\"]+)\"", text):
        if re.match(r"https?:|#|warble:", link):
            continue
        to = ROOT / link.removeprefix("/warble/") if link.startswith("/") else page.parent / link
        inside = to.resolve()
        made = inside.parent.name in ["pictures", "fonts"]
        if not made and not (inside.exists() or link == "/warble/"):
            yield f"links to {link}, which isn't there"


def main():
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    version = re.search(r'^version = "(.+)"', (ROOT / "Cargo.toml").read_text(), re.M)[1]
    pages = sorted(HERE.rglob("*.html"))
    bad = [f"{p.relative_to(ROOT)} {w}" for p in pages for w in wrong(p, version)]
    if bad:
        sys.exit("\n".join(bad))
    to = Path(sys.argv[1])
    shutil.copytree(HERE, to, dirs_exist_ok=True, ignore=shutil.ignore_patterns("*.py", "__pycache__"))
    for folder, source, names in [
        ("fonts", ROOT / "crates/warble-ui/fonts", FONTS),
        ("pictures", ROOT / ".github/pictures", PICTURES),
    ]:
        (to / folder).mkdir(exist_ok=True)
        for name in names:
            shutil.copy(source / name, to / folder / name)
    shutil.copy(ROOT / "apps/desktop/assets/app/warble-256.png", to / "pictures/icon.png")
    # GitHub would otherwise leave out files whose names start with an underscore.
    (to / ".nojekyll").touch()


if __name__ == "__main__":
    main()
