#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

"""Puts the website together: `python3 website/build.py <folder> [--early]`.

The pages are plain files in this folder. The fonts come from the app and the pictures from the README, so that there is
one copy of each. It fails if a page offers another version than the one in Cargo.toml, or loads something from another
site.

With `--early`, the pages say that the first version isn't out yet, and their downloads lead to the list of releases, which
has Warble Dev. That is for the time before the files they offer exist.
"""

import re
import shutil
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
FONTS = ["HankenGrotesk.ttf", "HankenGrotesk-OFL.txt", "WarbleSerif.ttf", "WarbleSerif-OFL.txt"]
PICTURES = ["room.webp", "room-dark.webp", "preview.png"]
RELEASES = "https://github.com/pjs/warble/releases"
# What the pages say before the first version is out, in place of what they say after it. `invite.js` needs the link `arm`.
EARLY = {
    "index.html": [
        (
            r'<p class="small">For a Windows PC with an ARM chip.*?</p>',
            f'<p class="small">The first version isn’t out yet. Until then, you can try <a id="arm" href="{RELEASES}">Warble '
            "Dev</a>, the test version: open the newest one in the list and pick the file for your system under "
            '<b>Assets</b>. <a href="#first">Why your PC may warn you the first time</a></p>',
        ),
        (r" On Ubuntu and Debian you can install the <a [^>]*>\.deb</a> instead, with <code>.*?</code>\.", ""),
    ],
    "bots/index.html": [
        (
            r"(<h1>.*?</h1>)",
            r"\1"
            "\n      <p><b>The first version isn’t out yet</b>, and the container comes with it. Until then, you can run bots with "
            f'<code>warble-headless</code> from the newest <a href="{RELEASES}">Warble Dev</a>, the test version.</p>',
        ),
    ],
}


def early(folder):
    for name, changes in EARLY.items():
        page = folder / name
        text = page.read_text()
        for old, new in changes:
            text, n = re.subn(old, new, text, flags=re.S)
            if n != 1:
                sys.exit(f"{name} has {n} places like {old}, not one")
        page.write_text(re.sub(re.escape(RELEASES) + r"/(download/[^\"]+|latest)", RELEASES, text))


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
    if len(sys.argv) not in [2, 3] or sys.argv[2:] not in [[], ["--early"]]:
        sys.exit(__doc__)
    version = re.search(r'^version = "(.+)"', (ROOT / "Cargo.toml").read_text(), re.M)[1]
    pages = sorted(HERE.rglob("*.html"))
    bad = [f"{p.relative_to(ROOT)} {w}" for p in pages for w in wrong(p, version)]
    if bad:
        sys.exit("\n".join(bad))
    to = Path(sys.argv[1])
    shutil.copytree(HERE, to, dirs_exist_ok=True, ignore=shutil.ignore_patterns("*.py", "__pycache__"))
    if sys.argv[2:]:
        early(to)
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
