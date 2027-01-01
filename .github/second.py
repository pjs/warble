#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

"""Puts what updates need at their second address, where Warble looks if GitHub doesn't answer any more.

    second.py check                        fails if a release couldn't be put there
    second.py release <folder> <version>   the signed list of a release and the packages on it
    second.py news <folder>                the news, and the notice if there is one

The second address is the package registry of a project on GitLab. Its number is in crates/warble-update/src/book.rs, and a
deploy token that may write packages and nothing else is in SECOND_TOKEN. As long as there is no number, this does nothing.
Nothing here has to be kept from being changed on the way, because Warble checks the signatures of all of it.
"""

import os
import re
import sys
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
# What people download by hand stays on GitHub.
PACKAGES = ["SHA256SUMS.txt", "SHA256SUMS.txt.sigs", "releases.*.json", "*-full.nupkg"]


def address():
    """The same that is built into the app."""
    book = (ROOT / "crates/warble-update/src/book.rs").read_text(encoding="utf-8")
    found = re.search(r'^const SECOND: &str = "(.*)";$', book, re.M)
    if not found:
        sys.exit("crates/warble-update/src/book.rs doesn't name the second address")
    return os.environ.get("SECOND_ADDRESS") or found[1]


def ask(request):
    """Tries again if the other side has a bad moment."""
    for left in reversed(range(5)):
        try:
            with urllib.request.urlopen(request, timeout=300) as r:
                return r.read()
        except urllib.error.HTTPError as e:
            if e.code < 500 and e.code != 429 or not left:
                raise
        except OSError:
            if not left:
                raise
        time.sleep(2 ** (5 - left))


def put(file, to):
    is_there = f"{to}/{file.name}"
    content = file.read_bytes()
    try:
        if ask(is_there) == content:
            print(f"{file.name} is there already")
            return
    except urllib.error.HTTPError as e:
        if e.code != 404:
            raise
    headers = {"Deploy-Token": os.environ["SECOND_TOKEN"], "Content-Type": "application/octet-stream"}
    ask(urllib.request.Request(is_there, content, headers, method="PUT"))
    # What counts is what someone without the token gets.
    if ask(is_there) != content:
        sys.exit(f"{is_there} isn't what was put there")
    print(f"{file.name} is there")


def main():
    if sys.argv[1:] == ["check"]:
        # The address is built into every copy, so a release without it can't be helped later.
        if not address():
            sys.exit("crates/warble-update/src/book.rs has no second address yet")
        if not os.environ.get("SECOND_TOKEN"):
            sys.exit("SECOND_TOKEN is missing")
        # What is in it changes each time, so this also shows that a file can be replaced there.
        with tempfile.TemporaryDirectory() as aside:
            file = Path(aside, "check.txt")
            file.write_text(f"{time.time()}\n")
            put(file, f"{address()}/check/1")
        return
    match sys.argv[1:]:
        case ["release", folder, version]:
            files = [f for p in PACKAGES for f in sorted(Path(folder).glob(p))]
            if len(files) < 4:
                sys.exit(f"{folder} isn't a release")
            to = f"warble/v{version}"
        case ["news", folder]:
            files = [Path(folder, "stable.txt"), *Path(folder).glob("notice.txt")]
            to = "updates/1"
        case _:
            sys.exit(__doc__)
    at = address()
    if not at:
        print("::warning::There is no second address for updates yet")
        return
    for f in files:
        put(f, f"{at}/{to}")


if __name__ == "__main__":
    main()
