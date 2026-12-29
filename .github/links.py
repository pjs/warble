#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

"""Checks that every link from the README, the release notes and the issue forms into this repository or its website leads
somewhere. Links to other places aren't followed, so that a check never fails because of someone else's server."""

import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
REPO, SITE = "https://github.com/pjs/warble", "https://pjs.github.io/warble/"
RAW = "https://raw.githubusercontent.com/pjs/warble/v{version}/"
# Pages that GitHub makes.
PAGES = re.compile(r"(|/(releases|discussions|issues|security/advisories/new|commits|stargazers)(/.*)?)")
LINK = re.compile(r"""\]\(([^)\s]+)\)|(?:src|srcset|href)=["']([^"']+)["']|^ *url: (\S+)$""", re.M)


def headings(text):
    """The places on a page that a link can jump to, as GitHub names them."""
    text = re.sub(r"^```.*?^```", "", text, flags=re.S | re.M)
    titles = re.findall(r"^#+ +(.*)$", text, re.M)
    return {re.sub(r"[^\w\- ]", "", t).strip().lower().replace(" ", "-") for t in titles}


def wrong(source, link):
    path, _, place = link.partition("#")
    if path.startswith(RAW):
        path = path.removeprefix(RAW)
    elif path.startswith(REPO):
        path = path.removeprefix(REPO)
        workflow = re.fullmatch(r"/actions/workflows/([\w.]+?)(/badge\.svg\?branch=\w+)?", path)
        form = re.fullmatch(r"/issues/new\?template=([\w.]+)", path)
        if workflow:
            return not (ROOT / ".github/workflows" / workflow[1]).is_file()
        if form:
            return not (ROOT / ".github/ISSUE_TEMPLATE" / form[1]).is_file()
        file = re.fullmatch(r"/(?:blob|tree)/main/(.+)", path)
        if not file:
            return not PAGES.fullmatch(path) or (path == "" and place and place not in headings(README.read_text()))
        path = file[1]
    elif path.startswith(SITE):
        page = ROOT / "website" / path.removeprefix(SITE)
        return not (page / "index.html" if page.is_dir() else page).is_file()
    elif re.match(r"[a-z]+:", path):
        return False
    elif path == "":
        return place not in headings(source.read_text())
    file = ROOT / path
    return not file.exists() or (place and file.suffix == ".md" and place not in headings(file.read_text()))


README = ROOT / "README.md"
bad = 0
sources = subprocess.run(
    ["git", "ls-files", "--cached", "--others", "--exclude-standard", "*.md", ".github/*.yml"],
    cwd=ROOT, check=True, capture_output=True, text=True,
).stdout.split()
for source in sorted(ROOT / s for s in sources):
    for found in LINK.finditer(source.read_text()):
        link = next(filter(None, found.groups()))
        if wrong(source, link):
            print(f"{source.relative_to(ROOT)}: {link} leads nowhere")
            bad += 1
sys.exit(bad != 0)
