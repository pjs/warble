#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

"""Puts what Warble's website says about updates into a new site, before that one replaces all of it: `live.py <site>`.
With `live.py <site> first` there may be none yet.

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
DAY = 86_400


def get(name):
    """Returns nothing only if the website answers that it has no such file."""
    # Without this, a copy from a while ago may come.
    ask = urllib.request.Request(f"{WEBSITE}/{name}", headers={"Cache-Control": "no-cache", "User-Agent": "Warble"})
    try:
        with urllib.request.urlopen(ask, timeout=60) as r:
            there, text = r.headers["Date"], r.read()
    except urllib.error.HTTPError as e:
        if e.code != 404:
            sys.exit(f"{name} can't be read from the website: {e}")
        there, text = e.headers["Date"], None
    except OSError as e:
        sys.exit(f"{name} can't be read from the website: {e}")
    if not there:
        sys.exit("the website doesn't say what time it is")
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
    if len(sys.argv) not in [2, 3] or sys.argv[2:] not in [[], ["first"]]:
        sys.exit(__doc__)
    new = Path(sys.argv[1], "updates")
    notice = get("notice.txt")
    ours = new / "notice.txt"
    if notice is not None:
        mine = ours.read_bytes() if ours.exists() else b""
        if mine != notice and (not mine or number(mine) <= number(notice)):
            sys.exit("the website has a notice that the new one lacks. Put it into website/updates/notice.txt first")
    news = get("stable.txt")
    if news is not None:
        new.mkdir(parents=True, exist_ok=True)
        (new / "stable.txt").write_bytes(news)
    elif not sys.argv[2:]:
        sys.exit("there are releases, but the website offers none. Something is wrong with it")


if __name__ == "__main__":
    main()
