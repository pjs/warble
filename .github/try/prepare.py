#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

"""Turns this checkout into "Warble Update Test", to try updates with: `prepare.py <folder for the keys>`.

It has an id, a data folder and keys of its own, and looks for updates only on this computer. The keys are made here and
never leave the machine. Nothing that comes out of this may be published.
"""

import os
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
OPENSSL = os.environ.get("OPENSSL", "openssl")
SITE = "http://127.0.0.1:8767"


def change(path, *pairs):
    p = ROOT / path
    text = p.read_text(encoding="utf-8")
    for old, new in pairs:
        if old not in text:
            sys.exit(f"{path} has no {old!r} any more, so this script has to follow")
        text = text.replace(old, new)
    p.write_text(text, encoding="utf-8")


def keys(name, folder):
    private, public = [], []
    for kind in ["ML-DSA-87", "SLH-DSA-SHA2-256s"]:
        key = subprocess.run([OPENSSL, "genpkey", "-algorithm", kind], check=True, capture_output=True, text=True).stdout
        private.append(key)
        public.append(subprocess.run([OPENSSL, "pkey", "-pubout"], input=key, check=True, capture_output=True, text=True).stdout)
    (ROOT / f"crates/warble-update/keys/{name}.pem").write_text("".join(public))
    with open(os.open(folder / f"{name}.pem", os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600), "w") as f:
        f.write("".join(private))


def main():
    folder = Path(sys.argv[1]).resolve()
    folder.mkdir(mode=0o700, parents=True, exist_ok=True)
    change("crates/warble-update/src/book.rs",
           ("https://pjs.github.io/warble/updates", f"{SITE}/updates"),
           ("https://github.com/pjs/warble/releases/download", f"{SITE}/files"))
    change("apps/desktop/src/os/update.rs",
           ("Net::new(SILENT, true)", "Net::new(SILENT, false)"),
           ("const FIRST: Duration = Duration::from_secs(15);", "const FIRST: Duration = Duration::from_secs(1);"))
    change("apps/desktop/src/os/mod.rs",
           ('"io.github.pjs.warble" }', '"io.github.pjs.warble.updatetest" }'),
           ('else { "Warble" }', 'else { "Warble Update Test" }'),
           ('else { "warble" }', 'else { "warble-update-test" }'))
    change("apps/desktop/pack/pack.py",
           ('ID = "io.github.pjs.warble"', 'ID = "io.github.pjs.warble.updatetest"'),
           ('else "Warble"\n', 'else "Warble Update Test"\n'),
           ('else "warble"\n', 'else "warble-update-test"\n'),
           ('"--signAppIdentity", "-"', '"--signAppIdentity", __import__("os").environ.get("TRY_IDENTITY", "-")'))
    for name in ["stable", "root"]:
        keys(name, folder)


if __name__ == "__main__":
    main()
