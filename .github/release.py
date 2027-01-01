#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

"""Writes and signs what Warble trusts when it updates itself.

    release.py list <folder> <channel> <version> [image digest]   writes SHA256SUMS.txt over all files in the folder
    release.py check <folder> <channel> <version>                 compares the files with it
    release.py sign <folder> <channel>                            writes SHA256SUMS.txt.sigs next to it
    release.py news <file> <version=share>... [lists=<folder>]    writes and signs what the website offers. What the file
                                                                  says now has to be what the website does, so that the
                                                                  new number is higher. With the lists of all versions
                                                                  that are offered now or named here, as `live.py` gets
                                                                  them, those that older data still needs stay offered
    release.py notice website/updates/notice.txt <update keys> today=<2027-01-31> [dev=<dev keys>] [news=<address>]
                      [files=<address>] [gone=<address>]
                                                                  replaces the update keys, after they were lost or taken.
                                                                  Only the newest notice counts, so it has to name all of
                                                                  them. Without `dev` it names the one in this
                                                                  repository. The day is asked for because a wrong clock
                                                                  would give it a number that nothing can follow
    release.py keys <folder>                                      checks the built-in keys against those of the last
                                                                  release, which are in the folder
    release.py verify <file> <channel>                            checks a signed list, or a signed news file

Signing takes both private keys, one after the other as PEM files, from the variable UPDATE_KEYS, and OpenSSL 3.5 or
later. For a notice they are the root keys, which stay offline. It only uses what comes with Python and OpenSSL, so nothing else ever runs near a key.
"""

import base64
import datetime
import hashlib
import os
import re
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OPENSSL = os.environ.get("OPENSSL", "openssl")
LIST, SIGNATURES = "SHA256SUMS.txt", "SHA256SUMS.txt.sigs"
RELEASE, NEWS, NOTICE = "# warble release 1", "warble news 1", "warble notice 1"
# What stands between a text and its signature when both are in one file.
MARK = "\nsignature\n"
# How long a signature of each kind is, in the order they are in: ML-DSA-87 and SLH-DSA-SHA2-256s.
SIZES = [4627, 29792]
IMAGE = "ghcr.io/pjs/warble"
NOTICE_FILE = ROOT / "website/updates/notice.txt"
PEM = re.compile(r"-----BEGIN [A-Z ]+-----.*?-----END [A-Z ]+-----\n?", re.S)


def digest(path):
    with open(path, "rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def oldest():
    """The oldest layout of someone's data that this version opens."""
    store = (ROOT / "crates/warble-sync/src/store.rs").read_text(encoding="utf-8")
    found = re.search(r"^pub const OLDEST: u32 = (\d+);$", store, re.M)
    if not found:
        sys.exit("crates/warble-sync/src/store.rs doesn't say which layout is the oldest that it opens")
    return found[1]


def needs():
    """The oldest systems that this version runs on. Warble skips a version that its computer is too old for."""
    places = {
        # The build of Windows.
        "windows": ("apps/desktop/pack/pack.py", r'f"win10\.0\.(\d+)-'),
        "macos": (".cargo/config.toml", r'^MACOSX_DEPLOYMENT_TARGET = "([\d.]+)"'),
        "glibc": ("apps/desktop/pack/AppRun", r'\[ "\$glibc" -lt (\d+) \]'),
    }
    for system, (file, where) in places.items():
        found = re.search(where, (ROOT / file).read_text(encoding="utf-8"), re.M)
        if not found:
            sys.exit(f"{file} doesn't say which {system} is the oldest that this runs on")
        yield f"# needs {system} {'2.' if system == 'glibc' else ''}{found[1]}"


def write_list(folder, channel, version, image=None):
    lines = [RELEASE, f"# channel {channel}", f"# version {version}", f"# opens {oldest()}", *needs()]
    if image:
        lines.append(f"# image {IMAGE}@{image}")
    files = [f for f in sorted(folder.iterdir()) if f.name not in [LIST, SIGNATURES]]
    lines += [f"{digest(f)}  {f.name}" for f in files]
    (folder / LIST).write_text("\n".join(lines) + "\n")


def check(folder, channel, version):
    lines = (folder / LIST).read_text().splitlines()
    if lines[:3] != [RELEASE, f"# channel {channel}", f"# version {version}"]:
        sys.exit(f"the list isn't for {version} of {channel}")
    named = dict(reversed(line.split("  ", 1)) for line in lines if not line.startswith("#"))
    there = {f.name: digest(f) for f in folder.iterdir() if f.name not in [LIST, SIGNATURES]}
    if named != there:
        sys.exit(f"the files aren't those of the list: {sorted(set(named.items()) ^ set(there.items()))}")


def openssl(*args):
    if subprocess.run([OPENSSL, *args], stdout=subprocess.DEVNULL).returncode:
        sys.exit("OpenSSL says no. Either a signature isn't right, or it is older than 3.5")


def public(channel):
    text = (ROOT / f"crates/warble-update/keys/{channel}.pem").read_text()
    keys = PEM.findall(text)
    if len(keys) != 2:
        sys.exit(f"crates/warble-update/keys/{channel}.pem has no keys yet, so nobody could check this")
    return keys


def verify_bytes(text, signature, channel):
    if len(signature) != sum(SIZES):
        sys.exit("the signature is damaged")
    context = text.split(b"\n", 1)[0].decode()
    with tempfile.TemporaryDirectory() as t:
        file, key, part = Path(t, "text"), Path(t, "key"), Path(t, "sig")
        file.write_bytes(text)
        for pem, size in zip(public(channel), SIZES):
            key.write_text(pem)
            part.write_bytes(signature[:size])
            signature = signature[size:]
            openssl("pkeyutl", "-verify", "-rawin", "-pubin", "-inkey", key, "-in", file, "-sigfile", part, "-pkeyopt",
                    f"context-string:{context}")


def sign_bytes(text, channel):
    """The first line says what it is, and is part of how it is signed, so that one can't pass for another."""
    keys = PEM.findall(os.environ.get("UPDATE_KEYS", ""))
    if len(keys) != 2:
        sys.exit("UPDATE_KEYS has to hold two private keys")
    context = text.split(b"\n", 1)[0].decode()
    signature = b""
    # Only this user can read the folder, and it is gone when this ends.
    with tempfile.TemporaryDirectory() as t:
        file, key, part = Path(t, "text"), Path(t, "key"), Path(t, "sig")
        file.write_bytes(text)
        for pem in keys:
            key.write_text(pem)
            openssl("pkeyutl", "-sign", "-rawin", "-inkey", key, "-in", file, "-out", part, "-pkeyopt",
                    f"context-string:{context}")
            signature += part.read_bytes()
    verify_bytes(text, signature, channel)
    return signature


def signed(file, channel):
    """Whether what the file says was signed by the key of today."""
    try:
        verify(file, channel)
    except SystemExit:
        return False
    return True


def next_number(file):
    """Warble refuses news and notices with a lower number than the last. So this is the time, unless a clock was ahead."""
    last = re.search(r"^number (\d+)$", file.read_text(), re.M) if file.exists() else None
    return max(int(time.time()), int(last[1]) + 1 if last else 0)


def write_news(file, offers):
    if file.exists() and not signed(file, "stable"):
        # The numbers start anew with each key.
        print("The last news weren't signed with the key of today, so their number doesn't count")
        file.unlink()
    lines = [NEWS, "channel stable", f"number {next_number(file)}"]
    lists = [Path(o.removeprefix("lists=")) for o in offers if o.startswith("lists=")]
    shares = {}
    for offer in offers:
        if offer.startswith("lists="):
            continue
        version, _, share = offer.partition("=")
        if not re.fullmatch(r"\d+\.\d+\.\d+", version) or not share.isdecimal() or int(share) > 100:
            sys.exit(f"{offer} isn't an offer. 0.2.0=100 offers version 0.2.0 to everyone")
        shares[version] = int(share)
    if lists:
        before = re.findall(r"^offer (\S+) (\d+)$", file.read_text(), re.M) if file.exists() else []
        for version in still_needed(shares, {v: int(s) for v, s in before}, lists[0]):
            print(f"Version {version} stays, because the newer ones don't open the data of some who still have it")
            shares[version] = 100
    lines += [f"offer {v} {s}" for v, s in shares.items()]
    write_signed(file, "\n".join(lines), "stable")


def still_needed(shares, before, lists):
    """Who comes back after a long break may have data that only an older version opens, and brings up to date. So that one
    stays for as long as no newer one for everyone opens as much. Naming it with a share of 0 takes it away."""

    def opens(version):
        found = re.search(r"^# opens (\d+)$", (lists / f"{version}.txt").read_text(), re.M)
        if not found:
            sys.exit(f"the list of {version} doesn't say what data it opens")
        return int(found[1])

    number = lambda version: [int(n) for n in version.split(".")]
    least, stay = None, []
    for version in sorted({*shares, *(v for v, s in before.items() if s == 100)}, key=number, reverse=True):
        if version in shares:
            counts = shares[version] == 100
        elif counts := least is None or opens(version) < least:
            stay.append(version)
        if counts:
            least = min(opens(version), least if least is not None else opens(version))
    return stay


def public_keys(file):
    pems = PEM.findall(file.read_text())
    if len(pems) != 2 or any("PUBLIC" not in p for p in pems):
        sys.exit(f"{file} has to hold two public keys")
    return pems


def write_notice(file, keys, more):
    """Warble finds this next to the news. Anyone can open it from a file too, and friends pass it on by themselves."""
    dev = ROOT / "crates/warble-update/keys/dev.pem"
    addresses, today = [], None
    for line in more:
        if line.startswith("dev="):
            dev = Path(line.removeprefix("dev="))
        elif line.startswith("today="):
            today = datetime.datetime.fromisoformat(line.removeprefix("today=") + "T12:00+00:00").timestamp()
        else:
            addresses.append(line)
    # It can be another day elsewhere.
    if today is None or abs(time.time() - today) > 1.5 * 86_400:
        sys.exit(f"Say which day it is, as in today=2027-01-31. This computer thinks that it is {datetime.date.today()}")
    for last in {file, NOTICE_FILE}:
        if last.exists():
            verify(last, "root")
    # It is one line with both, because the first versions only understand one key at the end.
    pairs = ["".join(pem.splitlines()[1:-1]) for pem in public_keys(dev)]
    lines = [NOTICE, f"number {max(next_number(file), next_number(NOTICE_FILE))}", " ".join(["dev", *pairs])]
    for line in addresses:
        if not re.fullmatch(r"(news|files|gone)=https://\S+", line):
            sys.exit(f"{line} isn't an address for news or files, or one that is gone")
        lines.append(line.replace("=", " ", 1))
    write_signed(file, "\n".join(lines) + "\n" + "".join(public_keys(keys)).strip(), "root")


def named(channel):
    """The update keys that the notice on the website names, if there is one."""
    if not NOTICE_FILE.exists():
        return None
    verify(NOTICE_FILE, "root")
    text = NOTICE_FILE.read_text().rpartition(MARK)[0]
    if channel == "stable":
        return ["".join(pem.splitlines()[1:-1]) for pem in PEM.findall(text + "\n")]
    return re.search(r"^dev (\S+) (\S+)$", text, re.M).groups()


def check_notice(channel):
    """Whoever has seen the notice trusts only what it names, and not what is built in."""
    keys = named(channel)
    if keys and list(keys) != ["".join(pem.splitlines()[1:-1]) for pem in public(channel)]:
        sys.exit(f"website/updates/notice.txt names another key than crates/warble-update/keys/{channel}.pem")


def check_keys(before):
    """A key that is built in may only change together with a notice, or older copies refuse everything from now on."""
    changed = lambda name: (before / name).read_text() != (ROOT / "crates/warble-update/keys" / name).read_text()
    if changed("root.pem"):
        sys.exit("the root key isn't that of the last release, so nobody who has that one could be told of a new key")
    if changed("stable.pem") and not named("stable"):
        sys.exit("the update key isn't that of the last release, and no notice tells people so")
    check_notice("stable")


def write_signed(file, text, channel):
    signed = base64.encodebytes(sign_bytes(text.encode() + b"\n", channel)).decode()
    file.parent.mkdir(parents=True, exist_ok=True)
    file.write_text(text + MARK + signed)


def verify(file, channel):
    if file.name == LIST:
        verify_bytes(file.read_bytes(), file.with_name(SIGNATURES).read_bytes(), channel)
        return
    text, mark, signed = file.read_text().rpartition(MARK)
    if not mark:
        sys.exit(f"{file} isn't signed")
    verify_bytes(text.encode() + b"\n", base64.b64decode(signed), channel)


def main():
    match sys.argv[1:]:
        case ["list", folder, channel, version, *image]:
            write_list(Path(folder), channel, version, *image)
        case ["check", folder, channel, version]:
            check(Path(folder), channel, version)
        case ["sign", folder, channel]:
            check_notice(channel)
            to = Path(folder, SIGNATURES)
            to.write_bytes(sign_bytes(Path(folder, LIST).read_bytes(), channel))
        case ["news", file, *offers]:
            check_notice("stable")
            write_news(Path(file), offers)
        case ["notice", file, keys, *more]:
            write_notice(Path(file), Path(keys), more)
        case ["keys", before]:
            check_keys(Path(before))
        case ["verify", file, channel]:
            verify(Path(file), channel)
        case _:
            sys.exit(__doc__)


if __name__ == "__main__":
    main()
