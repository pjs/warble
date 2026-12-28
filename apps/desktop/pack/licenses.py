#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

"""Collects the licenses of everything that ends up inside Warble: `licenses.py <file> <package> <target>...`.

Most of them ask that their text travels with the program.
"""

import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
NAMES = re.compile(r"^(licen[cs]e|copying|notice|unlicense|copyright)", re.I)
# What isn't a crate.
MORE = [
    ("Hanken Grotesk", "OFL-1.1", ["crates/warble-ui/fonts/HankenGrotesk-OFL.txt"]),
    ("JetBrains Mono", "OFL-1.1", ["crates/warble-ui/fonts/JetBrainsMono-OFL.txt"]),
    ("Source Serif, as Warble Serif", "OFL-1.1", ["crates/warble-ui/fonts/WarbleSerif-OFL.txt"]),
    ("Lucide icons", "ISC", ["apps/desktop/assets/icons-LICENSE.txt"]),
]


def crates(package, target):
    """The crates that are linked into the program, without those that only help to build or test it."""
    run = ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", target]
    data = json.loads(subprocess.run(run, cwd=ROOT, check=True, capture_output=True).stdout)
    known = {p["id"]: p for p in data["packages"]}
    needs = {n["id"]: n["deps"] for n in data["resolve"]["nodes"]}
    todo = [i for i, p in known.items() if p["name"] == package and i in data["workspace_members"]]
    seen = set()
    while todo:
        at = todo.pop()
        if at in seen:
            continue
        seen.add(at)
        todo += [d["pkg"] for d in needs[at] if any(k["kind"] is None for k in d["dep_kinds"])]
    return [known[i] for i in seen if i not in data["workspace_members"]]


def texts(folder, named):
    """The license files of a crate, and those of C code that it brings along."""
    files = [f for f in sorted(folder.rglob("*")) if f.is_file() and NAMES.match(f.name)]
    files = [f for f in files if f.suffix.lower() in ["", ".txt", ".md", ".mit", ".apache", ".bsd"] or "LICENSE" in f.name]
    if named and (folder / named).is_file():
        files.append((folder / named).resolve())
    return list(dict.fromkeys(f.read_text(encoding="utf-8", errors="replace").strip() for f in files))


def main():
    if len(sys.argv) < 4:
        sys.exit(__doc__)
    to, package, targets = sys.argv[1], sys.argv[2], sys.argv[3:]
    parts = {}
    for t in targets:
        for p in crates(package, t):
            found = texts(Path(p["manifest_path"]).parent, p["license_file"])
            by = ", ".join(re.sub(r" *<[^>]*>", "", a) for a in p["authors"])
            about = (p["license"] or "see below") + (f", by {by}" if by else "")
            parts[f"{p['name']} {p['version']}"] = (about, p["repository"], found)
    for name, about, files in MORE:
        parts[name] = (about, None, [(ROOT / f).read_text(encoding="utf-8").strip() for f in files])

    # Many share the same text, so each text is there once, after the names of those that use it.
    shared = {}
    for name in sorted(parts, key=str.lower):
        for text in parts[name][2]:
            shared.setdefault(text, []).append(name)
    out = ["Warble is made with the work of others. This is what they are called, and under which licenses they are.", ""]
    for name in sorted(parts, key=str.lower):
        about, home, _ = parts[name]
        out.append(f"{name}: {about}" + (f" ({home})" if home else ""))
    for text, names in shared.items():
        out += ["", "=" * 80, ", ".join(names), "=" * 80, "", text]
    Path(to).write_text("\n".join(out) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
