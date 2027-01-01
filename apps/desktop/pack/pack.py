#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

"""Builds what people download, for the system that it runs on: `pack.py <folder> app|headless`.

`app` makes the installer and what updates need. It takes `vpk`, which is `dotnet tool install -g vpk --version 1.2.161`,
and on Linux also `mksquashfs` and `dpkg-dev`. `headless` makes Warble without a window for a Linux server.

WARBLE_CHANNEL=dev and WARBLE_VERSION=0.2.0-dev.7 make a nightly build. Without WARBLE_FROM=github, the app doesn't
update itself.
"""

import json
import os
import platform
import plistlib
import re
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
ICONS = HERE.parent / "assets/app"
DEV = os.environ.get("WARBLE_CHANNEL", "").lower() == "dev"
CARGO = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
VERSION = os.environ.get("WARBLE_VERSION") or re.search(r'^version = "(.+)"', CARGO, re.M)[1]
if DEV and "WARBLE_COMMIT" not in os.environ:
    # The nightly builds say what they were made from.
    commit = subprocess.run(["git", "rev-parse", "--short=9", "HEAD"], cwd=ROOT, capture_output=True, text=True)
    if commit.returncode == 0:
        os.environ["WARBLE_COMMIT"] = commit.stdout.strip()
if "SOURCE_DATE_EPOCH" not in os.environ:
    # Some libraries and packages have a time in them. It is the one of the last change to the code.
    at = subprocess.run(["git", "log", "-1", "--format=%ct"], cwd=ROOT, capture_output=True, text=True)
    os.environ["SOURCE_DATE_EPOCH"] = at.stdout.strip() or "0"
ID = "io.github.pjs.warble" + (".dev" if DEV else "")
TITLE = "Warble Dev" if DEV else "Warble"
# The name of its links, its icons and its command.
SHORT = "warble-dev" if DEV else "warble"
FILE = f"{TITLE.replace(' ', '-')}-{VERSION}"
ABOUT = "Voice and text chat for groups"
PAPERS = ["LICENSE", "APP-STORE-EXCEPTION.md"]


def run(*command, **more):
    print("+", *command, flush=True)
    return subprocess.run([str(c) for c in command], check=True, **more)


def again(times, *command):
    """Runs something that fails now and then for no reason of ours."""
    for left in reversed(range(times)):
        try:
            return run(*command)
        except subprocess.CalledProcessError:
            if not left:
                raise
            time.sleep(10)


def cargo(target, *what, static=False):
    """Builds something and says where it is. Without a target, that is where every other build is too."""
    env = dict(os.environ)
    to = Path(env.get("CARGO_TARGET_DIR", ROOT / "target")).absolute()
    flags = env.get("RUSTFLAGS", "").split()
    if static:
        # So that it needs nothing that has to be installed first.
        flags += ["-C", "target-feature=+crt-static"]
    # The same code makes the same program in any folder and at any time, so anyone can compare theirs with a download.
    home = Path(env.get("CARGO_HOME", Path.home() / ".cargo")).absolute()
    flags += [f"--remap-path-prefix={old}={new}" for old, new in [(ROOT, "/warble"), (to, "/target"), (home, "/cargo")]]
    env["CARGO_ENCODED_RUSTFLAGS"] = "\x1f".join(flags)
    with tempfile.TemporaryDirectory() as aside:
        if os.name == "posix":
            # Opus is in C and writes the names of its files into the program. OpenSSL does that with every option that it
            # is built with, so this one is only for what CMake builds.
            also = Path(aside, "also")
            also.write_text(f'#!/bin/sh\nexec "$@" "-ffile-prefix-map={home}=/cargo"\n')
            also.chmod(0o755)
            env["CMAKE_C_COMPILER_LAUNCHER"] = str(also)
        run("cargo", "build", "--release", "--locked", *(["--target", target] if target else []), *what, cwd=ROOT, env=env)
    return Path(to, target or "", "release")


def starts(program):
    """Stops here if a system library that it needs isn't found. What is only packed would hide that."""
    run(program, "--version")


def papers(folder, package, *targets):
    folder.mkdir(parents=True, exist_ok=True)
    for name in PAPERS:
        shutil.copy(ROOT / name, folder)
    run(sys.executable, HERE / "licenses.py", folder / "THIRD-PARTY.txt", package, *targets)


def vpk(system, folder, out, channel, *more):
    """Makes the packages for updates, and the first download."""
    out.mkdir(parents=True, exist_ok=True)
    run("vpk", f"[{system}]", "pack", "--yes", "--skip-updates", "--packId", ID, "--packVersion", VERSION, "--packDir",
        folder, "--packTitle", TITLE, "--packAuthors", "The Warble Contributors", "--channel", channel,
        # What Velopack makes of the version before and the changes isn't the file that is signed, so nobody could use it.
        "--delta", "None", "--outputDir", out, *more)
    # They are for other ways of updating.
    for name in [f"assets.{channel}.json", f"RELEASES-{channel}"]:
        (out / name).unlink(missing_ok=True)
    # Only this version is wanted, if there is another one in the folder.
    feed = out / f"releases.{channel}.json"
    assets = json.loads(feed.read_text(encoding="utf-8"))["Assets"]
    for a in assets:
        if a["Version"] != VERSION:
            (out / a["FileName"]).unlink()
    ours = [a for a in assets if a["Version"] == VERSION]
    feed.write_text(json.dumps({"Assets": ours}, indent=1) + "\n", encoding="utf-8")


def windows(work, out):
    # Either kind of PC builds the app for its own kind.
    arch, target = {
        "AMD64": ("x64", "x86_64-pc-windows-msvc"),
        "ARM64": ("arm64", "aarch64-pc-windows-msvc"),
    }[platform.machine()]
    folder = work / "app"
    papers(folder, "warble", target)
    built = cargo(target, "-p", "warble", "--bin", "warble", "--bin", "warble-console", static=True)
    shutil.copy(built / "warble.exe", folder / "Warble.exe")
    # Consoles look for this one first. It waits for the app and shows what it says.
    shutil.copy(built / "warble-console.exe", folder / "warble.com")
    starts(folder / "warble.com")
    built = cargo(target, "-p", "warble-keys", "--no-default-features", static=True)
    shutil.copy(built / "warble-keys.exe", folder)
    run(sys.executable, HERE / "exe.py", *sorted(folder.glob("*.exe")), folder / "warble.com")
    icon = ICONS / ("dev/warble.ico" if DEV else "warble.ico")
    # 22000 is the first Windows 11. The installer says so on an older one. Warble is made for 25H2 and later, but
    # nothing in it needs that, so it doesn't stop on 24H2.
    vpk("win", folder, out, f"windows-{arch}", "--runtime", f"win10.0.22000-{arch}", "--mainExe", "Warble.exe",
        "--icon", icon, "--aumid", ID, "--shortcuts", "StartMenuRoot", "--noPortable")
    (out / f"{ID}-windows-{arch}-Setup.exe").replace(out / f"{FILE}-windows-{arch}-setup.exe")


def macos(work, out):
    target = "aarch64-apple-darwin"
    app = work / f"{TITLE}.app"
    programs, resources = app / "Contents/MacOS", app / "Contents/Resources"
    programs.mkdir(parents=True)
    papers(resources, "warble", target)
    shutil.copy(cargo(target, "-p", "warble", "--bin", "warble") / "warble", programs / "Warble")
    shutil.copy(ICONS / ("dev/warble.icns" if DEV else "warble.icns"), resources / "Warble.icns")
    about = {
        "CFBundleIdentifier": ID,
        "CFBundleName": TITLE,
        "CFBundleDisplayName": TITLE,
        "CFBundleExecutable": "Warble",
        "CFBundleIconFile": "Warble",
        "CFBundlePackageType": "APPL",
        "CFBundleInfoDictionaryVersion": "6.0",
        "CFBundleShortVersionString": VERSION.split("-")[0],
        "CFBundleVersion": VERSION.replace("-dev", ""),
        "CFBundleURLTypes": [{"CFBundleURLName": ID, "CFBundleURLSchemes": [SHORT]}],
        "LSApplicationCategoryType": "public.app-category.social-networking",
        "LSMinimumSystemVersion": "26.0",
        "NSHighResolutionCapable": True,
        "NSHumanReadableCopyright": "Copyright (C) The Warble Contributors",
        "NSMicrophoneUsageDescription": "Your friends hear you through it when you join voice.",
        "NSAudioCaptureUsageDescription": "Your friends hear the sound of what you share.",
        "NSCameraUsageDescription": "Warble reads the code on another device with it. It never records video.",
        "NSBonjourServices": ["_warble._udp"],
        "NSLocalNetworkUsageDescription": "Warble finds friends on the same network, and connects to them directly.",
        "NSFaceIDUsageDescription": "It opens the lock in front of your identity.",
    }
    with open(app / "Contents/Info.plist", "wb") as f:
        plistlib.dump(about, f)
    # A signature that names nobody. Macs don't start a program without one.
    vpk("osx", app, out, "macos", "--mainExe", "Warble", "--noInst", "--signAppIdentity", "-", "--signEntitlements",
        HERE / "warble.entitlements")
    disk = work / "disk"
    disk.mkdir()
    whole = out / f"{ID}-macos-Portable.zip"
    run("ditto", "-x", "-k", whole, disk)
    whole.unlink()
    run("codesign", "--verify", "--deep", "--strict", disk / f"{TITLE}.app")
    starts(disk / f"{TITLE}.app/Contents/MacOS/Warble")
    (disk / "Applications").symlink_to("/Applications")
    # It fills a disk that it can't let go of while macOS still looks through the new files on it.
    # Left to itself, it counts only what the files take on this disk, and a file whose empty parts aren't stored takes less
    # here than in there. What stays free in there costs nothing, as it is packed.
    size = sum(f.stat().st_size for f in disk.rglob("*") if f.is_file() and not f.is_symlink())
    print(f"{size >> 20} MB go in, and {shutil.disk_usage(work).free >> 20} MB are free here", flush=True)
    again(10, "hdiutil", "create", "-volname", TITLE, "-srcfolder", disk, "-size", f"{(size >> 20) * 5 // 4 + 50}m",
          "-format", "ULMO", "-ov", out / f"{FILE}-macos-arm64.dmg")


def desktop_file(command):
    return f"""[Desktop Entry]
Type=Application
Name={TITLE}
Comment={ABOUT}
Exec={command} %u
Icon={SHORT}
Terminal=false
Categories=Network;InstantMessaging;
MimeType=x-scheme-handler/{SHORT};
StartupNotify=true
StartupWMClass={SHORT}
"""


def icons(to):
    shutil.copytree(ICONS / ("dev/hicolor" if DEV else "hicolor"), to, dirs_exist_ok=True)


# The libraries that Warble opens without, and the packages that have them on Ubuntu and Debian.
LATE = {
    "libasound.so.2": "libasound2t64 | libasound2",
    "libdbus-1.so.3": "libdbus-1-3",
    "libpipewire-0.3.so.0": "libpipewire-0.3-0t64 | libpipewire-0.3-0",
    "libudev.so.1": "libudev1",
}


def linux(work, out):
    target = "x86_64-unknown-linux-gnu"
    program = cargo(None, "-p", "warble", "--bin", "warble") / "warble"
    needs = run("objdump", "-p", program, capture_output=True, text=True).stdout
    if early := [lib for lib in LATE if lib in needs]:
        raise SystemExit(f"Warble wouldn't start without {', '.join(early)}. See crates/warble-late.")

    folder = work / "Warble.AppDir"
    (folder / "usr/bin").mkdir(parents=True)
    papers(folder / f"usr/share/doc/{SHORT}", "warble", target)
    shutil.copy(program, folder / "usr/bin/warble")
    starts(folder / "usr/bin/warble")
    icons(folder / "usr/share/icons/hicolor")
    largest = folder / f"usr/share/icons/hicolor/256x256/apps/{SHORT}.png"
    shutil.copy(largest, folder / f"{SHORT}.png")
    shutil.copy(largest, folder / ".DirIcon")
    (folder / f"{ID}.desktop").write_text(desktop_file("warble"))
    start = folder / "AppRun"
    shutil.copy(Path(__file__).with_name("AppRun"), start)
    start.chmod(0o755)
    vpk("linux", folder, out, "linux-x64", "--mainExe", "warble", "--icon", largest)
    # An update replaces the file and leaves its name as it is, so the name has no version.
    (out / f"{ID}-linux-x64.AppImage").replace(out / f"{TITLE.replace(' ', '-')}-linux-x86_64.AppImage")
    # The nightly build is only offered as an AppImage, because a `.deb` can't update itself.
    if not DEV:
        deb(work / "deb", out, program, folder / f"usr/share/doc/{SHORT}")


def deb(folder, out, program, docs):
    (folder / "usr/bin").mkdir(parents=True)
    shutil.copy(program, folder / "usr/bin/warble")
    icons(folder / "usr/share/icons/hicolor")
    shutil.copytree(docs, folder / "usr/share/doc/warble")
    (folder / "usr/share/doc/warble/LICENSE").rename(folder / "usr/share/doc/warble/copyright")
    entry = folder / f"usr/share/applications/{ID}.desktop"
    entry.parent.mkdir(parents=True)
    entry.write_text(desktop_file("warble"))
    # What the program is linked to. The others are only looked for once it runs, and LATE has the packages of some.
    (work := folder / "debian").mkdir()
    (work / "control").write_text("Source: warble\n")
    found = run("dpkg-shlibdeps", "-O", "--ignore-missing-info", "usr/bin/warble", cwd=folder, capture_output=True, text=True)
    shutil.rmtree(work)
    linked = found.stdout.strip().removeprefix("shlibs:Depends=")
    size = sum(f.stat().st_size for f in folder.rglob("*") if f.is_file()) // 1024
    (folder / "DEBIAN").mkdir()
    (folder / "DEBIAN/control").write_text(f"""Package: warble
Version: {VERSION}
Architecture: amd64
Maintainer: The Warble Contributors <1572227+pjs@users.noreply.github.com>
Installed-Size: {size}
Depends: {linked}, {", ".join(LATE.values())}, libxkbcommon0, libxkbcommon-x11-0, libvulkan1 | libgl1
Recommends: mesa-vulkan-drivers, fonts-noto-color-emoji, xdg-desktop-portal, xdg-utils, gnome-keyring | kwalletmanager
Section: net
Priority: optional
Homepage: https://pjs.github.io/warble/
Description: Peer-to-peer voice and text chat for groups
 Voice, text chat, screen sharing and files between the PCs of friends, with
 end-to-end encryption and no central server or account.
""")
    for f in folder.rglob("*"):
        f.chmod(0o755 if f.is_dir() or f.parent.name == "bin" else 0o644)
    run("dpkg-deb", "--root-owner-group", "-Zxz", "--build", folder, out / f"warble_{VERSION}_amd64.deb")


def headless(work, out):
    arch = platform.machine()
    target = f"{arch}-unknown-linux-gnu"
    program = cargo(None, "-p", "warble-headless") / "warble-headless"
    name = f"warble-headless-{VERSION}-linux-{arch}"
    papers(work / name, "warble-headless", target)
    shutil.copy(program, work / name)
    starts(work / name / "warble-headless")
    out.mkdir(parents=True, exist_ok=True)
    same = ["--owner=0", "--group=0", "--mode=u=rwX,go=rX", "--sort=name", "--mtime", "@" + os.environ["SOURCE_DATE_EPOCH"]]
    run("tar", *same, "-czf", out / f"{name}.tar.gz", "-C", work, name)


def main():
    if len(sys.argv) != 3 or sys.argv[2] not in ["app", "headless"]:
        sys.exit(__doc__)
    out = Path(sys.argv[1]).resolve()
    with tempfile.TemporaryDirectory() as t:
        make = {"Windows": windows, "Darwin": macos, "Linux": linux}[platform.system()]
        (headless if sys.argv[2] == "headless" else make)(Path(t), out)
    for f in sorted(out.iterdir()):
        print(f"{f.stat().st_size / 1e6:8.1f} MB  {f.name}")


if __name__ == "__main__":
    main()
