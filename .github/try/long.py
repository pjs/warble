#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

"""Runs tests over and over until the time is up: `long.py tests <minutes> <part> <parts>`, or `long.py junk <minutes> <target>`.

What is printed here is public, so it only says which test failed, how often, and how to do the same again. What the test
had to say stays away, because it may show how to do harm before that is mended.
"""

import json
import os
import random
import re
import subprocess
import sys
import time
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


def programs():
    """Every test program of the workspace, with the folder that it wants to run in."""
    r = subprocess.run(["cargo", "test", "--workspace", "--locked", "--no-run", "--message-format=json"], cwd=ROOT,
                       stdout=subprocess.PIPE, text=True, check=True)
    for line in r.stdout.splitlines():
        m = json.loads(line)
        if m.get("executable") and m.get("profile", {}).get("test"):
            yield Path(m["executable"]), Path(m["manifest_path"]).parent


def tests(minutes, part, parts):
    every = []
    for program, folder in programs():
        out = subprocess.run([program, "--list", "--format=terse"], cwd=folder, capture_output=True, text=True).stdout
        names = [line.removesuffix(": test") for line in out.splitlines() if line.endswith(": test")]
        every += [(program, folder, n) for n in names]
    # Each part gets other ones, so that together they have all of them.
    mine = sorted(every, key=lambda t: (t[0].name.rsplit("-", 1)[0], t[2]))[part::parts]
    print(f"{len(mine)} of {len(every)} tests", flush=True)
    end, runs, bad, slowest = time.time() + minutes * 60, 0, Counter(), {}

    def one(test):
        program, folder, name = test
        # Those that try random things try more of them.
        left, runs = end - time.time(), str(random.choice([3, 10, 30]))
        if left < 1:
            return None
        short, began = f"{program.name.rsplit('-', 1)[0]} {name}", time.time()
        try:
            r = subprocess.run([program, "--exact", name], cwd=folder, env={**os.environ, "WARBLE_RUNS": runs},
                               capture_output=True, timeout=min(600, left + 60))
            ok = r.returncode == 0
        except subprocess.TimeoutExpired:
            # Only one that had its whole time counts, and not one that the end of all of it cut short.
            ok = left + 60 < 600
        if not ok:
            print(f"FAILED {short} with WARBLE_RUNS={runs}", flush=True)
        return short, ok, time.time() - began

    while time.time() < end:
        random.shuffle(mine)
        # Most of the time of many tests is waiting, so two at once take nothing from each other.
        with ThreadPoolExecutor(2) as pool:
            for done in filter(None, pool.map(one, mine)):
                short, ok, secs = done
                runs += 1
                bad[short] += not ok
                slowest[short] = max(slowest.get(short, 0), secs)
    print(f"{runs} runs, {sum(bad.values())} failed")
    for name, n in (+bad).most_common():
        print(f"  {n} times: {name}")
    for name, secs in sorted(slowest.items(), key=lambda s: -s[1])[:5]:
        print(f"  slowest: {name}, {secs:.1f} s")
    return bool(+bad)


def junk(minutes, target):
    seed = random.randrange(1, 2**31)
    command = ["cargo", "fuzz", "run", target, "--", f"-seed={seed}", "-timeout=20", "-rss_limit_mb=3000", "-print_final_stats=1"]
    print("+", *command, flush=True)
    r = subprocess.run([*command, f"-max_total_time={minutes * 60}"], cwd=ROOT, capture_output=True, text=True)
    count = re.search(r"number_of_executed_units:\s*(\d+)", r.stderr)
    print(f"{count[1] if count else '?'} tries, {'FAILED: run the same again on your own computer to see why' if r.returncode else 'nothing broke'}")
    return bool(r.returncode)


if __name__ == "__main__":
    what, minutes = sys.argv[1], int(sys.argv[2])
    sys.exit(tests(minutes, int(sys.argv[3]), int(sys.argv[4])) if what == "tests" else junk(minutes, sys.argv[3]))
