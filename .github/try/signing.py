#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

"""Which kind of signature lets macOS take a new version of an app for the same one? `signing.py <folder>` on a Mac.

It makes a tiny app twice, as an old and a new version, signs both in several ways, gives the old one the microphone, the
screen and an entry in the Keychain, puts the new one in its place, and asks it what it still has. `signing.py identity
<name>` only makes a certificate that signs and prints its hash. The certificates are made here for the test, and nobody may
ever trust them. It changes the Mac it runs on, so it is only for one that is thrown away afterwards.
"""

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ID = "io.github.pjs.warble.signingtest"
APP = Path("/Applications/Warble Signing Test.app")
OPENSSL = os.environ.get("OPENSSL", "openssl")
MINE, ENTRIES = "warble-try-signing.keychain-db", "warble-try-entries.keychain-db"
WORD = "only-for-a-test"
ROOT = Path(__file__).resolve().parents[2]

SWIFT = """
import AVFoundation
import CoreGraphics
import Foundation
import Security

// VERSION
let out = CommandLine.arguments[1], what = CommandLine.arguments[2]
let entry: [CFString: Any] = [kSecClass: kSecClassGenericPassword, kSecAttrService: "ID", kSecAttrAccount: "database"]
// Instead of asking for the password, the Keychain then says that it would have.
SecKeychainSetUserInteractionAllowed(false)
var said: [String: Any] = ["version": "VERSION"]
var add = entry.merging([kSecValueData: Data("made up".utf8)]) { $1 }
if what == "make for all" {
    // An entry that names no app, so any may read it.
    var access: SecAccess?
    said["access"] = SecAccessCreate("made up" as CFString, nil, &access)
    for acl in SecAccessCopyMatchingACLList(access!, kSecACLAuthorizationDecrypt) as! [SecACL] {
        said["rule"] = SecACLSetContents(acl, nil, "made up" as CFString, [])
    }
    add[kSecAttrAccess] = access!
}
if what == "make again" {
    said["removed"] = SecItemDelete(entry as CFDictionary)
}
if what.hasPrefix("make") {
    said["made"] = SecItemAdd(add as CFDictionary, nil)
}
var got: CFTypeRef?
said["keychain"] = SecItemCopyMatching(entry.merging([kSecReturnData: true]) { $1 } as CFDictionary, &got)
said["microphone"] = AVCaptureDevice.authorizationStatus(for: .audio).rawValue
said["screen"] = CGPreflightScreenCaptureAccess()
if what == "ask" {
    // What a person gets to see then is in the picture that is taken meanwhile.
    AVCaptureDevice.requestAccess(for: .audio) { _ in }
    said["asked for the screen"] = CGRequestScreenCaptureAccess()
    RunLoop.current.run(until: Date(timeIntervalSinceNow: 12))
    said["screen afterwards"] = CGPreflightScreenCaptureAccess()
}
try! JSONSerialization.data(withJSONObject: said).write(to: URL(fileURLWithPath: out))
"""


def sh(*command, good=True, **more):
    r = subprocess.run([str(c) for c in command], capture_output=True, text=True, **more)
    if good and r.returncode:
        sys.exit(f"{command[0]} {command[1]} failed: {r.stdout}{r.stderr}")
    return (r.stdout + r.stderr).strip()


def keychain(name):
    if name not in sh("security", "list-keychains", "-d", "user"):
        sh("security", "create-keychain", "-p", WORD, name)
        old = [x.strip().strip('"') for x in sh("security", "list-keychains", "-d", "user").splitlines()]
        sh("security", "list-keychains", "-d", "user", "-s", *old, name)
    sh("security", "set-keychain-settings", name)
    sh("security", "unlock-keychain", "-p", WORD, name)


def openssl(*command, **more):
    return sh(OPENSSL, *command, **more)


def certificate(folder, name, above=None):
    """Makes a key with a certificate for signing programs, signed by itself or by the one above. Returns its hash."""
    key, cert, p12 = (folder / f"{name}.{e}" for e in ("key", "pem", "p12"))
    ca = name.endswith("root")
    extra = ["basicConstraints=critical,CA:TRUE", "keyUsage=critical,keyCertSign"] if ca else [
        "basicConstraints=critical,CA:FALSE", "keyUsage=critical,digitalSignature", "extendedKeyUsage=critical,codeSigning"]
    by = ["-CA", folder / f"{above}.pem", "-CAkey", folder / f"{above}.key"] if above else []
    openssl("req", "-x509", "-newkey", "rsa:3072", "-nodes", "-keyout", key, "-out", cert, "-days", "3650", "-sha256",
            "-subj", f"/CN=Warble try, {name}", *by, *[x for e in extra for x in ("-addext", e)])
    if not ca:
        keychain(MINE)
        chain = ["-certfile", folder / f"{above}.pem"] if above else []
        openssl("pkcs12", "-export", "-legacy", "-inkey", key, "-in", cert, *chain, "-out", p12, "-passout", f"pass:{WORD}")
        sh("security", "import", p12, "-k", MINE, "-P", WORD, "-T", "/usr/bin/codesign")
        sh("security", "set-key-partition-list", "-S", "apple-tool:,apple:,codesign:", "-s", "-k", WORD, MINE)
    return openssl("x509", "-in", cert, "-noout", "-fingerprint", "-sha1").split("=")[1].replace(":", "")


def build(folder, version):
    app = folder / version / APP.name
    (app / "Contents/MacOS").mkdir(parents=True)
    source = folder / f"{version}.swift"
    source.write_text(SWIFT.replace("VERSION", version).replace('"ID"', f'"{ID}"'))
    sh("swiftc", "-suppress-warnings", source, "-o", app / "Contents/MacOS/Test")
    (app / "Contents/Info.plist").write_text(f"""<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict><key>CFBundleIdentifier</key><string>{ID}</string><key>CFBundleExecutable</key><string>Test</string>
<key>CFBundlePackageType</key><string>APPL</string><key>CFBundleVersion</key><string>{version}</string>
<key>LSUIElement</key><true/><key>NSMicrophoneUsageDescription</key><string>A test.</string></dict></plist>""")
    return app


def put(app, sign, rule):
    shutil.rmtree(APP, ignore_errors=True)
    shutil.copytree(app, APP)
    more = [f"-r=designated => {rule}"] if rule else []
    sh("codesign", "--force", "--options", "runtime", "--entitlements", ROOT / "apps/desktop/pack/warble.entitlements",
       "--sign", sign, *more, APP)
    return re.search(r"designated => (.+)", sh("codesign", "-d", "-r-", APP))[1]


def ask(folder, what):
    out = folder / "said.json"
    out.unlink(missing_ok=True)
    said = sh("open", "-n", "-W", APP, "--args", out, what, good=False, timeout=60)
    return json.loads(out.read_text()) if out.exists() else {"failed": said}


def grant(folder, rule):
    """What macOS writes down when someone allows the microphone and the screen."""
    blob = folder / "rule.bin"
    sh("csreq", f"-r={rule}", "-b", blob)
    base = "Library/Application Support/com.apple.TCC/TCC.db"
    for file, service in ((Path.home() / base, "Microphone"), (Path("/") / base, "ScreenCapture")):
        said = sh("sudo", "sqlite3", file, "INSERT OR REPLACE INTO access (service, client, client_type, auth_value, auth_reason, "
           f"auth_version, csreq, flags) VALUES ('kTCCService{service}', '{ID}', 0, 2, 2, 1, X'{blob.read_bytes().hex()}', 0)", good=False)
        if said:
            print(service, "can't be allowed here:", said, sh("sudo", "find", "/Library", "/private/var", Path.home() / "Library",
                                                              "-name", "TCC*.db", good=False), sep="\n", flush=True)
    forget_cache()


def forget_cache():
    sh("sudo", "killall", "tccd", good=False)
    time.sleep(2)


def entries(folder, old, new, sign):
    """The entry in the Keychain is asked about even for the same certificate. What would get around that?"""
    found = {}
    for name, first, then in (("an entry for all apps", "make for all", "read"), ("the new version makes its own", "make", "make again")):
        clean()
        put(old, sign, None)
        made = ask(folder, first)
        put(new, sign, None)
        found[name] = {"old version": made, "new version": ask(folder, then), "and again": ask(folder, "read")}
    clean()
    put(old, sign, None)
    ask(folder, "make")
    put(new, sign, None)
    asked = ask(folder, "read")
    hashes = re.findall(r"CDHash=(\w+)", sh("codesign", "-d", "-vvv", APP))
    said = sh("security", "set-generic-password-partition-list", "-S", ",".join(f"cdhash:{h}" for h in hashes), "-s", ID,
              "-k", WORD, ENTRIES, good=False)
    found["its hash added to the entry"] = {"before": asked, "after": ask(folder, "read"), "said": said[-600:]}
    return found


def asks(folder, old, new, out):
    """Does macOS ask again after an update without a certificate, or does it say nothing because of the old answer?"""
    found = {}
    for name, forget in (("as it is", False), ("after the app has its old answers forgotten", True)):
        clean()
        known = put(old, "-", None)
        ask(folder, "read")
        grant(folder, known)
        had = ask(folder, "read")
        put(new, "-", None)
        forget_cache()
        # An app can do this itself, without the password of the Mac, if it may at all.
        said = [sh("tccutil", "reset", s, ID, good=False) for s in ("Microphone", "ScreenCapture")] if forget else None
        picture = subprocess.Popen(["sh", "-c", 'sleep 9; screencapture -x "$1"', "sh", out / f"asks-{'forgotten' if forget else 'as-it-is'}.png"])
        found[name] = {"old version": had, "forgotten": said, "new version": ask(folder, "ask")}
        picture.wait()
        sh("killall", "Test", good=False)
        rows = [sh("sudo", "sqlite3", b / "Library/Application Support/com.apple.TCC/TCC.db",
                   f"SELECT service, auth_value FROM access WHERE client = '{ID}'", good=False) for b in (Path.home(), Path("/"))]
        found[name]["what macOS has written down"] = rows
    return found


def clean():
    for service in ("Microphone", "ScreenCapture"):
        sh("tccutil", "reset", service, ID, good=False)
        sh("sudo", "tccutil", "reset", service, ID, good=False)
    sh("security", "delete-generic-password", "-s", ID, good=False)
    forget_cache()


def main(out):
    out.mkdir(parents=True, exist_ok=True)
    folder = Path(tempfile.mkdtemp())
    keychain(ENTRIES)
    sh("security", "default-keychain", "-d", "user", "-s", ENTRIES)
    one, other = certificate(folder, "one"), certificate(folder, "other")
    root = certificate(folder, "root")
    first, renewed = certificate(folder, "first", "root"), certificate(folder, "renewed", "root")
    ours = f'identifier "{ID}" and certificate root = H"{root}"'
    old, new = build(folder, "1"), build(folder, "2")
    found = {}
    for name, a, b, rule in (
        ("no certificate, as now", "-", "-", None),
        ("the same certificate", one, one, None),
        ("from no certificate to one", "-", one, None),
        ("another certificate", one, other, None),
        ("a renewed certificate under the same root", first, renewed, ours),
    ):
        clean()
        known = put(old, a, rule)
        before = ask(folder, "make")
        grant(folder, known)
        had = ask(folder, "read")
        now_known = put(new, b, rule)
        forget_cache()
        has = ask(folder, "read")
        # Only if the old version had everything does it say something that the new one hasn't.
        fair = had.get("screen") is True and had.get("keychain") == 0
        found[name] = {"old rule": known, "new rule": now_known, "before": before, "old version": had, "new version": has, "fair": fair,
                       "keeps": {"microphone": has.get("microphone") == 3 if had.get("microphone") == 3 else None, "screen": has.get("screen") is True, "keychain": has.get("keychain") == 0}}
        print(name, json.dumps(found[name], indent=1), flush=True)
        if name == "the same certificate":
            found[name]["Gatekeeper"] = sh("spctl", "--assess", "-vv", APP, good=False)
    found["asks"] = asks(folder, old, new, out)
    print("asks", json.dumps(found["asks"], indent=1), flush=True)
    for name, sign in (("no certificate", "-"), ("the same certificate", one)):
        found[f"entries, {name}"] = entries(folder, old, new, sign)
        print("entries,", name, json.dumps(found[f"entries, {name}"], indent=1), flush=True)
    clean()
    shutil.rmtree(APP, ignore_errors=True)
    shutil.rmtree(folder)
    (out / "signing.json").write_text(json.dumps(found, indent=1))
    sys.exit(0 if all(f.get("fair", True) for f in found.values()) else "An old version didn't have everything, so this says too little.")


if __name__ == "__main__":
    if sys.argv[1] == "identity":
        with tempfile.TemporaryDirectory() as d:
            print(certificate(Path(d), sys.argv[2]))
    else:
        main(Path(sys.argv[1]).resolve())
