#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

"""Puts what Warble's website says about updates into a new site, before that one replaces all of it: `live.py <site>
<lists> <version>...`. With `first` in front of the versions there may be none yet.

The second folder gets the signed list of each version that is offered now, and of those that are named. `release.py news`
reads there what data they open.

It stops if the website has a notice that the new site lacks. Whoever hasn't seen that one would trust a lost key for
good. It also stops if this computer's clock is wrong, because news and notices are numbered by the time.
"""

import email.utils
import re
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

WEBSITE = "https://pjs.github.io/warble/updates"
RELEASES = "https://github.com/pjs/warble/releases/download"
DAY = 86_400


def get(address):
    """Returns nothing only if the answer is that there is no such file."""
    # Without this, a copy from a while ago may come.
    ask = urllib.request.Request(address, headers={"Cache-Control": "no-cache", "User-Agent": "Warble"})
    try:
        with urllib.request.urlopen(ask, timeout=60) as r:
            there, text = r.headers["Date"], r.read()
    except urllib.error.HTTPError as e:
        if e.code != 404:
            sys.exit(f"{address} can't be read: {e}")
        there, text = e.headers["Date"], None
    except OSError as e:
        sys.exit(f"{address} can't be read: {e}")
    if not there:
        sys.exit(f"{address} doesn't say what time it is")
    off = time.time() - email.utils.parsedate_to_datetime(there).timestamp()
    if abs(off) > DAY:
        sys.exit(f"this computer's clock is {off / DAY:.1f} days off, so nothing may be signed here")
    return text


def number(text):
    found = re.search(rb"^number (\d+)$", text, re.M)
    if not found:
        sys.exit("what the website has isn't news or a notice")
    return int(found[1])


def main():
    if len(sys.argv) < 3:
        sys.exit(__doc__)
    new, lists, versions = Path(sys.argv[1], "updates"), Path(sys.argv[2]), sys.argv[3:]
    is_first = versions[:1] == ["first"]
    notice = get(f"{WEBSITE}/notice.txt")
    ours = new / "notice.txt"
    if notice is not None:
        mine = ours.read_bytes() if ours.exists() else b""
        if mine != notice and (not mine or number(mine) <= number(notice)):
            sys.exit("the website has a notice that the new one lacks. Put it into website/updates/notice.txt first")
    news = get(f"{WEBSITE}/stable.txt")
    if news is not None:
        new.mkdir(parents=True, exist_ok=True)
        (new / "stable.txt").write_bytes(news)
    elif not is_first:
        sys.exit("there are releases, but the website offers none. Something is wrong with it")
    offered = re.findall(r"^offer (\S+) ", (news or b"").decode(), re.M)
    lists.mkdir(parents=True, exist_ok=True)
    for v in {*offered, *versions[is_first:]}:
        found = get(f"{RELEASES}/v{v}/SHA256SUMS.txt")
        if found is None:
            sys.exit(f"version {v} has no release")
        (lists / f"{v}.txt").write_bytes(found)


if __name__ == "__main__":
    main()
