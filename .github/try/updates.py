#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

"""Updates "Warble Update Test" on a Mac in every place and every way that goes wrong: `updates.py <builds> <folder> [case]...`.

`builds` holds a folder for each version, as `pack.py` and `release.py` leave it, in the order they are to be offered. What
was found ends up in `updates.json` and as pictures in the other folder. It changes the Mac it runs on, so it is only for
one that is thrown away afterwards. Without names it runs all cases.
"""

import functools
import getpass
import http.server
import json
import os
import plistlib
import re
import shutil
import signal
import subprocess
import sys
import threading
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import release  # noqa: E402

ID, TITLE = "io.github.pjs.warble.updatetest", "Warble Update Test"
HOME = Path.home()
DATA = HOME / "Library/Application Support" / TITLE
CACHE = HOME / "Library/Caches/velopack" / ID
AGENT = HOME / "Library/LaunchAgents" / f"{ID}.plist"
# Where something of an app can stay behind.
PLACES = [HOME / "Library" / d for d in (
    "Application Support", "Caches", "Caches/velopack", "HTTPStorages", "LaunchAgents", "Logs", "Preferences",
    "Saved Application State", "WebKit")] + [Path(d) for d in (
    "/Applications", "/Library/Application Support", "/Library/Caches", "/Library/LaunchAgents", "/Library/Logs", "/tmp",
    "/var/tmp", os.environ.get("TMPDIR", "/tmp"))]


def sh(*command, **more):
    try:
        r = subprocess.run([str(c) for c in command], capture_output=True, text=True, **{"timeout": 240, **more})
    except subprocess.TimeoutExpired:
        return 124, f"{command[0]} got no answer"
    return r.returncode, (r.stdout + r.stderr).strip()


def until(f, secs, every=0.05):
    end = time.time() + secs
    while True:
        if r := f():
            return r
        if time.time() > end:
            return None
        time.sleep(every)


def running(word):
    """The processes whose command has this in it, apart from this script and the web server."""
    out = {}
    for line in sh("ps", "-axo", "pid=,command=")[1].splitlines():
        pid, _, command = line.strip().partition(" ")
        if word in command and "updates.py" not in command:
            out[int(pid)] = command
    return out


class Test:
    def __init__(self, builds, out):
        self.builds, self.out, self.found = builds, out, {}
        self.versions = sorted(d.name for d in builds.iterdir() if d.is_dir())
        self.site = out / "site"
        (self.site / "files").mkdir(parents=True, exist_ok=True)
        for v in self.versions:
            (self.site / "files" / f"v{v}").symlink_to(builds / v)
        handler = functools.partial(http.server.SimpleHTTPRequestHandler, directory=self.site)
        handler.func.log_message = lambda *_: None
        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 8767), handler)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.news = 0

    def offer(self, *versions):
        # Each one needs a higher number than the one before, which is the time in seconds.
        while int(time.time()) <= self.news:
            time.sleep(0.2)
        self.news = int(time.time())
        release.write_news(self.site / "updates/stable.txt", [f"{v}=100" for v in versions])

    def say(self, case, what, value, good=None):
        self.found.setdefault(case, []).append({"what": what, "value": value, "good": good})
        print({None: "    ", True: "ok  ", False: "BAD "}[good], f"{case}: {what}:", value, flush=True)
        (self.out / "updates.json").write_text(json.dumps(self.found, indent=1, default=str))

    def shot(self, name):
        sh("screencapture", "-x", self.out / f"{name}.png")

    # ---- the app ----

    def stop(self):
        for word in (f"{TITLE}.app/Contents/MacOS", ID):
            for pid in running(word):
                sh("sudo", "kill", "-9", pid)
        until(lambda: not running(f"{TITLE}.app/Contents/MacOS"), 5)

    def clean(self, app=None):
        self.stop()
        for p in (DATA, CACHE, AGENT):
            sh("sudo", "rm", "-rf", p)
        for p in (Path("/Applications"), HOME / "Applications", HOME / "Downloads", app and app.parent):
            if p:
                sh("sudo", "rm", "-rf", p / f"{TITLE}.app")
        sh("security", "delete-generic-password", "-s", ID)
        for p in PLACES:
            for left in (p.glob("*") if p.exists() else []):
                if re.search("velopack|updatetest|warble.update.test", left.name, re.I):
                    sh("sudo", "rm", "-rf", left)

    def image(self, version):
        return next((self.builds / version).glob("*.dmg"))

    def put(self, version, folder):
        """Copies the app out of the disk image, as someone does with the mouse."""
        code, out = sh("hdiutil", "attach", "-nobrowse", "-plist", self.image(version), )
        assert code == 0, out
        at = next(e["mount-point"] for e in plistlib.loads(out[out.index("<?xml"):].encode())["system-entities"] if "mount-point" in e)
        sh("sudo", "mkdir", "-p", folder)
        # What is there goes first, or the two would be mixed.
        sh("sudo", "rm", "-rf", folder / f"{TITLE}.app")
        assert (r := sh("sudo", "ditto", Path(at, f"{TITLE}.app"), folder / f"{TITLE}.app"))[0] == 0, r
        sh("sudo", "chown", "-R", f"{os.getuid()}:{os.getgid()}", folder / f"{TITLE}.app")
        if folder.is_relative_to(HOME):
            sh("sudo", "chown", f"{os.getuid()}:{os.getgid()}", folder)
        sh("hdiutil", "detach", "-force", at)
        return folder / f"{TITLE}.app"

    def log(self, data=DATA):
        try:
            return (data / "warble.log").read_text()
        except OSError:
            return ""

    def open(self, app, secs=20, data=None):
        """Opens it the way the Finder does, and waits until it has written that it started. Returns its process."""
        before = self.log(data or DATA).count(f"{TITLE} 0.")
        env = ["--env", f"WARBLE_DIR={data}"] if data else []
        # Warble asks nobody for updates before someone is set up.
        new = [] if ((data or DATA) / "warble.db").exists() else ["--args", "--set-up", "Ada"]
        # It waits for as long as macOS shows a question about the app.
        code, out = sh("open", "-n", *env, app, *new, timeout=30)
        if code:
            return None, out
        ok = until(lambda: self.log(data or DATA).count(f"{TITLE} 0.") > before, secs)
        own = [p for p, c in running(f"{TITLE}.app/Contents/MacOS/Warble").items()]
        return (max(own) if own else None) if ok else None, out

    def quit(self, app, data=None):
        env = {**os.environ, **({"WARBLE_DIR": str(data)} if data else {})}
        subprocess.run([app / "Contents/MacOS/Warble", "quit"], env=env, capture_output=True, timeout=30)
        return until(lambda: not running(str(app / "Contents/MacOS/Warble")), 15)

    def version(self, app):
        try:
            return plistlib.loads((app / "Contents/Info.plist").read_bytes())["CFBundleVersion"]
        except OSError:
            return None

    def rule(self, app):
        found = re.search(r"designated => (.+)", sh("codesign", "-d", "-r-", app)[1])
        return found[1] if found else "nothing"

    def state(self, data=DATA):
        try:
            return json.loads((data / "updates.json").read_text())
        except (OSError, ValueError):
            return {}

    def ready(self, secs=60, data=DATA):
        return bool(until(lambda: self.state(data).get("ready"), secs))

    # ---- looking at it ----

    def leftovers(self):
        out = []
        for p in dict.fromkeys(PLACES):
            for f in (p.glob("*") if p.exists() else []):
                if re.search("velopack|updatetest|warble.update.test", f.name, re.I):
                    out.append(str(f))
        out += [str(f) for f in CACHE.rglob("*")]
        return sorted(set(out))

    def look(self, case, app, version):
        """Everything that has to be right after an update."""
        say = functools.partial(self.say, case)
        say("version in place", self.version(app), self.version(app) == version)
        code, out = sh("codesign", "--verify", "--deep", "--strict", app)
        say("signature", out or "fine", code == 0)
        say("marks on the app", sh("xattr", app)[1].split())
        say("owner and rights", sh("stat", "-f", "%Su:%Sg %Sp", app)[1])
        text = self.log()
        say("last version that started", (re.findall(rf"{TITLE} (\S+) on", text) or [None])[-1], f"{TITLE} {version} on" in text)
        say("its own copies running", len(running(f"{TITLE}.app/Contents/MacOS/Warble")))
        say("installers still running", list(running("UpdateMac").values()), not running("UpdateMac"))
        say("left on the disk", self.leftovers())
        say("errors in its log", [x for x in text.splitlines() if " ERROR " in x or " WARN " in x][-8:])

    def update(self, case, app, first=True):
        """From one version to the next, by quitting and opening again. Returns whether it came through."""
        old, new = self.versions[:2]
        if first:
            self.offer(old)
            pid, out = self.open(app)
            self.say(case, "the old version starts", out or pid, bool(pid))
            if not pid:
                self.shot(f"{case}-does-not-start")
                return False
        self.offer(old, new)
        self.quit(app)
        pid, out = self.open(app)
        ok = self.ready()
        self.say(case, "the update is downloaded", ok, ok)
        if not ok:
            self.say(case, "what its log says", self.log().splitlines()[-8:])
            return False
        self.quit(app)
        began = time.time()
        sh("open", "-n", app)
        ok = until(lambda: f"{TITLE} {new} on" in self.log(), 60)
        self.say(case, "seconds until the new version runs", round(time.time() - began, 1), bool(ok))
        time.sleep(3)
        if not ok:
            self.shot(f"{case}-after")
            self.say(case, "asks for a password", list(running("osascript").values()) + list(running("SecurityAgent.bundle").values()))
            self.say(case, "everything of it that runs", list(running("pdate").values()))
            log = HOME / f"Library/Logs/velopack_{ID}.log"
            for line in log.read_text().splitlines()[-45:] if log.exists() else []:
                print("      installer:", line, flush=True)
        return bool(ok)

    # ---- the cases ----

    def normal(self, case, folder):
        app = self.put(self.versions[0], folder)
        self.update(case, app)
        self.look(case, app, self.versions[1])
        self.shot(case)

    def case_applications(self, case):
        self.normal(case, Path("/Applications"))

    def case_twice(self, case):
        """Two updates in a row, so that the new version also has to install one."""
        self.normal(case, Path("/Applications"))
        self.once_more(case, Path("/Applications", f"{TITLE}.app"))

    def once_more(self, case, app):
        third = self.versions[2]
        self.offer(*self.versions)
        self.quit(app)
        self.open(app)
        ok = until(lambda: third in str(self.state().get("ready") or ""), 60)
        self.say(case, "the next update is downloaded", bool(ok), bool(ok))
        self.quit(app)
        self.open(app)
        until(lambda: f"{TITLE} {third} on" in self.log(), 60)
        self.look(case, app, third)

    def case_own_applications(self, case):
        self.normal(case, HOME / "Applications")

    def case_odd_folder(self, case):
        self.normal(case, HOME / "Spiele & Töne 'neu' 語")

    def case_other_disk(self, case):
        """What is unpacked on one disk can't just be moved to another."""
        image = self.out / "small.dmg"
        sh("hdiutil", "create", "-size", "400m", "-fs", "APFS", "-volname", "Second", "-ov", image)
        sh("hdiutil", "attach", "-nobrowse", image)
        try:
            self.normal(case, Path("/Volumes/Second"))
            # It clears up a little after its start.
            until(lambda: not self.beside("Second"), 40)
            self.say(case, "left beside the app", self.beside("Second"), not self.beside("Second"))
            self.once_more(case, Path("/Volumes/Second", f"{TITLE}.app"))
            until(lambda: not self.beside("Second"), 40)
            self.say(case, "left beside the app", self.beside("Second"), not self.beside("Second"))
        finally:
            self.stop()
            sh("hdiutil", "detach", "-force", "/Volumes/Second")

    def beside(self, volume):
        return [f.name for f in Path("/Volumes", volume).glob(".warble-update*")]

    def case_exfat(self, case):
        """A disk as cameras and sticks have it, which can't swap two folders in one step. Ended halfway, an installer could
        leave no Warble there, so it has to stay open with the old version and say why."""
        image = self.out / "stick.dmg"
        sh("hdiutil", "create", "-size", "600m", "-fs", "ExFAT", "-volname", "STICK", "-ov", image)
        print("     attach:", sh("hdiutil", "attach", "-nobrowse", image)[1].splitlines()[-1:], flush=True)
        folder = Path("/Volumes/STICK")
        try:
            app = self.put(self.versions[0], folder)
            self.offer(*self.versions[:2])
            pid, out = self.open(app)
            self.say(case, "it starts", out or pid, bool(pid))
            time.sleep(8)
            kept = self.state().get("ready")
            self.say(case, "no update is kept that can't be installed", kept, not kept)
            self.say(case, "left beside the app", self.beside("STICK"), not self.beside("STICK"))
            self.quit(app)
            pid, out = self.open(app)
            self.say(case, "still the old one, which starts", self.version(app), bool(pid) and self.version(app) == self.versions[0])
            self.shot(case)
            self.say(case, "its log", self.log().splitlines()[-8:])
        finally:
            self.stop()
            sh("hdiutil", "detach", "-force", folder)

    def case_from_image(self, case):
        """Opened inside the disk image, where nothing can be replaced."""
        sh("hdiutil", "attach", "-nobrowse", self.image(self.versions[0]))
        app = Path("/Volumes", TITLE, f"{TITLE}.app")
        try:
            self.offer(*self.versions[:2])
            pid, out = self.open(app)
            self.say(case, "it starts", out or pid, bool(pid))
            time.sleep(8)
            self.say(case, "no update is kept that can't be installed", self.state().get("ready"), not self.state().get("ready"))
            self.say(case, "its log", self.log().splitlines()[-6:])
            self.shot(case)
        finally:
            self.stop()
            sh("hdiutil", "detach", "-force", app.parent)

    def case_downloads(self, case):
        """Opened where it was unpacked, with the mark that a browser leaves."""
        app = self.put(self.versions[0], HOME / "Downloads")
        mark = f"0083;{int(time.time()):x};Safari;"
        sh("xattr", "-r", "-w", "com.apple.quarantine", mark, app)
        self.say(case, "what Gatekeeper says", sh("spctl", "--assess", "-vv", app)[1])
        self.say(case, "Gatekeeper is", sh("spctl", "--status")[1])
        self.offer(*self.versions[:2])
        pid, out = self.open(app)
        self.shot(case)
        where = running(f"{TITLE}.app/Contents/MacOS/Warble")
        self.say(case, "it starts", out or pid)
        self.say(case, "where it runs", list(where.values()))
        self.say(case, "Gatekeeper in the system's log", sh("log", "show", "--last", "1m", "--style", "compact", "--predicate",
                 'process == "syspolicyd" AND eventMessage CONTAINS "updatetest"')[1].splitlines()[-6:])
        time.sleep(8)
        self.say(case, "no update is kept that can't be installed", self.state().get("ready"), not self.state().get("ready"))

    def case_quarantined(self, case):
        """In Applications, still with the mark: what does the new version have?"""
        app = self.put(self.versions[0], Path("/Applications"))
        sh("xattr", "-r", "-w", "com.apple.quarantine", f"01c3;{int(time.time()):x};Safari;", app)
        self.update(case, app)
        self.look(case, app, self.versions[1])

    def case_locked_folder(self, case):
        """Nobody but an administrator may change anything in the folder."""
        folder = Path("/Applications/Locked")
        app = self.put(self.versions[0], folder)
        sh("sudo", "chown", "-R", "root:wheel", folder)
        sh("sudo", "chmod", "755", folder)
        try:
            self.offer(*self.versions[:2])
            pid, out = self.open(app)
            self.say(case, "it starts", out or pid, bool(pid))
            time.sleep(8)
            self.say(case, "no update is kept that can't be installed", self.state().get("ready"), not self.state().get("ready"))
            self.say(case, "its log", self.log().splitlines()[-6:])
            self.quit(app)
            self.open(app)
            time.sleep(5)
            self.say(case, "still the old one", self.version(app), self.version(app) == self.versions[0])
            self.shot(case)
        finally:
            self.stop()
            sh("sudo", "rm", "-rf", folder)

    def case_other_owner(self, case):
        """Another user of this Mac put it into Applications, which every administrator may change."""
        app = self.put(self.versions[0], Path("/Applications"))
        sh("sudo", "sysadminctl", "-addUser", "updatetester", "-password", "only-for-a-test", "-admin")
        sh("sudo", "chown", "-R", "updatetester:staff", app)
        try:
            self.offer(*self.versions[:2])
            pid, out = self.open(app)
            self.say(case, "it starts", out or pid, bool(pid))
            time.sleep(8)
            kept = self.state().get("ready")
            self.say(case, "no update is kept that can't be installed", kept, not kept)
            self.quit(app)
            pid, out = self.open(app)
            self.say(case, "still the old one", self.version(app), self.version(app) == self.versions[0])
            self.say(case, "it still starts afterwards", out or pid, bool(pid))
            self.shot(f"{case}-again")
            self.say(case, "its log", self.log().splitlines()[-12:])
        finally:
            self.stop()
            sh("sudo", "sysadminctl", "-deleteUser", "updatetester")

    def case_cut_off_apart(self, case):
        """The installer is ended while it works on a second disk. What it leaves beside the app goes at the next start."""
        image = self.out / "cut.dmg"
        sh("hdiutil", "create", "-size", "900m", "-fs", "APFS", "-volname", "Cut", "-ov", image)
        sh("hdiutil", "attach", "-nobrowse", image)
        folder, (old, new) = Path("/Volumes/Cut"), self.versions[:2]
        try:
            for n in range(6):
                self.clean(folder / f"{TITLE}.app")
                app = self.put(old, folder)
                self.offer(old, new)
                self.open(app)
                if not self.ready():
                    self.say(case, f"try {n}", self.log().splitlines()[-5:], False)
                    return
                self.quit(app)
                subprocess.Popen(["open", "-n", app])
                until(lambda: running("UpdateMac"), 20, 0.005)
                time.sleep(n * 0.07)
                for pid in running("UpdateMac"):
                    try:
                        os.kill(pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                time.sleep(0.5)
                there, whole = self.version(app), sh("codesign", "--verify", "--deep", "--strict", app)[0] == 0
                left = [str(p.relative_to(folder)) for d in folder.glob(".warble-update*") for p in [d, *d.glob("*"), *d.glob("*/*")]]
                self.say(case, f"try {n}, ended after {n * 0.07:.2f} s", f"{there}, beside it {left}", whole and there in (old, new))
                self.stop()
                # No further update is to come in between.
                self.offer(there or old)
                pid, out = self.open(app)
                self.say(case, f"try {n}, the next start", out or self.version(app), bool(pid))
                until(lambda: not self.beside("Cut"), 30)
                self.say(case, f"try {n}, left beside the app", self.beside("Cut"), not self.beside("Cut"))
        finally:
            self.stop()
            sh("hdiutil", "detach", "-force", folder)

    def case_link(self, case):
        """Started through a link on another disk. The app itself has to be replaced, and the link has to stay one."""
        image = self.out / "linked.dmg"
        sh("hdiutil", "create", "-size", "600m", "-fs", "APFS", "-volname", "Linked", "-ov", image)
        sh("hdiutil", "attach", "-nobrowse", image)
        folder, link = Path("/Volumes/Linked"), HOME / "Downloads" / f"{TITLE}.app"
        old, new = self.versions[:2]
        try:
            app = self.put(old, folder)
            sh("mkdir", "-p", link.parent)
            link.symlink_to(app)

            def start():
                # The Finder would look up where the link leads, so it is started by its path.
                first = [] if (DATA / "warble.db").exists() else ["--set-up", "Ada"]
                before = self.log().count(f"{TITLE} 0.")
                subprocess.Popen([link / "Contents/MacOS/Warble", *first], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                return until(lambda: self.log().count(f"{TITLE} 0.") > before, 20)

            def quit():
                subprocess.run([link / "Contents/MacOS/Warble", "quit"], capture_output=True, timeout=30)
                return until(lambda: not running(f"{TITLE}.app/Contents/MacOS/Warble"), 15)

            self.offer(old, new)
            self.say(case, "the old version starts", *[bool(start())] * 2)
            self.say(case, "the update is downloaded", *[self.ready()] * 2)
            quit()
            start()
            self.say(case, "the new version runs", *[bool(until(lambda: f"{TITLE} {new} on" in self.log(), 60))] * 2)
            self.say(case, "the link is still one", *[link.is_symlink()] * 2)
            self.look(case, app, new)
            until(lambda: not self.beside("Linked"), 40)
            self.say(case, "left beside the app", self.beside("Linked"), not self.beside("Linked"))
        finally:
            self.stop()
            if link.is_symlink():
                link.unlink()
            sh("hdiutil", "detach", "-force", folder)

    def case_no_administrator(self, case):
        """Someone without an administrator's rights: a copy of their own is updated, and the one for everybody isn't."""
        me = getpass.getuser()
        back = f"dseditgroup -o edit -a {me} -t user admin"
        # Should this script lose its own rights, they come back by themselves.
        subprocess.Popen(["sudo", "sh", "-c", f"sleep 420; {back}"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        everybody = self.put(self.versions[0], Path("/Applications"))
        sh("sudo", "chown", "-R", "root:wheel", everybody)
        sh("sudo", "dseditgroup", "-o", "edit", "-d", me, "-t", "user", "admin")
        try:
            until(lambda: not os.access("/Applications", os.W_OK), 60, 1)
            able = os.access("/Applications", os.W_OK)
            self.say(case, "may change the Applications folder", able, not able)
            self.offer(*self.versions[:2])
            pid, out = self.open(everybody)
            self.say(case, "the one for everybody starts", out or pid, bool(pid))
            time.sleep(8)
            kept = self.state().get("ready")
            self.say(case, "no update is kept that can't be installed", kept, not kept)
            self.say(case, "its log", self.log().splitlines()[-4:])
            self.stop()
            for p in (DATA, CACHE):
                sh("sudo", "rm", "-rf", p)
            sh("security", "delete-generic-password", "-s", ID)
            self.normal(case, HOME / "Applications")
        finally:
            self.stop()
            self.say(case, "the rights are back", sh("sudo", "-n", *back.split())[1] or "yes")

    def case_cut_off(self, case):
        """The installer is ended at many moments. A whole Warble has to be there each time, and the next start has to work."""
        old, new = self.versions[:2]
        name = f"{TITLE}.app/Contents/MacOS/Warble"
        for n in range(16):
            app = self.put(old, Path("/Applications"))
            self.offer(old)
            self.open(app)
            self.offer(old, new)
            self.quit(app)
            self.open(app)
            if not self.ready():
                self.say(case, f"try {n}", "no update came", False)
                self.say(case, "what its log says", self.log().splitlines()[-8:])
                self.shot(f"{case}-{n}")
                return
            self.quit(app)
            subprocess.Popen(["open", "-n", app])
            pids = until(lambda: running("UpdateMac"), 20, 0.005)
            began = time.time()
            # It is done after about half a second.
            time.sleep(n * 0.035)
            for pid in running("UpdateMac"):
                try:
                    os.kill(pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
            after = round(time.time() - began, 2)
            time.sleep(0.5)
            there, whole = self.version(app), sh("codesign", "--verify", "--deep", "--strict", app)[0] == 0
            self.say(case, f"try {n}, ended after {after} s", f"{there}, {'whole' if whole else 'NOT WHOLE'}, installers: {len(pids or {})}",
                     whole and there in (old, new))
            self.stop()
            if there:
                pid, out = self.open(app)
                self.say(case, f"try {n}, the next start", out or self.version(app), bool(pid))
                time.sleep(2)
            self.say(case, f"try {n}, left on the disk", self.leftovers())
            self.clean(app)

    def case_full_disk(self, case):
        """There is space for the app, but not for a second one beside it."""
        image = self.out / "full.dmg"
        size = int(sh("du", "-sm", self.put(self.versions[0], Path("/Applications")))[1].split()[0])
        sh("hdiutil", "create", "-size", f"{size + 45}m", "-fs", "APFS", "-volname", "Full", "-ov", image)
        sh("hdiutil", "attach", "-nobrowse", image)
        try:
            app = self.put(self.versions[0], Path("/Volumes/Full"))
            self.offer(*self.versions[:2])
            pid, out = self.open(app)
            time.sleep(8)
            self.say(case, "space left", sh("df", "-m", "/Volumes/Full")[1].splitlines()[-1])
            self.say(case, "its log", self.log().splitlines()[-6:])
            self.quit(app)
            pid, out = self.open(app)
            self.say(case, "it still starts", out or pid, bool(pid))
            whole = sh("codesign", "--verify", "--deep", "--strict", app)[0] == 0
            self.say(case, "it is whole", self.version(app), whole)
            self.shot(case)
        finally:
            self.stop()
            sh("hdiutil", "detach", "-force", "/Volumes/Full")

    def case_two_copies(self, case):
        """A second copy with other data runs while the first one installs the update."""
        app, other = self.put(self.versions[0], Path("/Applications")), self.out / "second"
        self.offer(self.versions[0])
        self.open(app)
        self.open(app, data=other)
        self.say(case, "copies running", len(running(f"{TITLE}.app/Contents/MacOS/Warble")))
        self.offer(*self.versions[:2])
        self.stop()
        self.open(app, data=other)
        self.open(app)
        both = self.ready() and self.ready(data=other)
        self.say(case, "both have the update", both, both)
        own = [p for p in running(f"{TITLE}.app/Contents/MacOS/Warble")]
        subprocess.run([app / "Contents/MacOS/Warble", "quit"], capture_output=True, timeout=30)
        sh("open", "-n", app)
        until(lambda: self.version(app) == self.versions[1], 30)
        time.sleep(5)
        alive = [p for p in own if p in running(f"{TITLE}.app/Contents/MacOS/Warble")]
        self.say(case, "the second copy still runs", alive, bool(alive))
        self.look(case, app, self.versions[1])
        self.stop()
        pid, out = self.open(app, data=other)
        self.say(case, "the second copy starts again", out or pid, bool(pid))

    def case_keychain_and_permissions(self, case):
        """macOS knows an app by its signature. Does it take the new version for the same one?"""
        app = self.put(self.versions[0], Path("/Applications"))
        rule = self.rule(app)
        self.say(case, "how macOS knows the old version", rule)
        self.offer(self.versions[0])
        self.open(app)
        self.say(case, "the key is in the Keychain", sh("security", "find-generic-password", "-s", ID)[0] == 0)
        sh("security", "set-keychain-settings")
        ok = self.update(case, app, first=False)
        self.shot(f"{case}-after")
        asks = {p: c for p, c in running("SecurityAgent").items() if "SecurityAgent.bundle" in c}
        self.say(case, "the Keychain asks for a password after the update", list(asks.values()), ok and not asks)
        self.say(case, "its log", self.log().splitlines()[-6:])
        self.say(case, "how macOS knows the new version", self.rule(app))
        code, out = sh("codesign", "--verify", f"-R={rule}", app)
        self.say(case, "macOS takes both for the same app, so that permissions stay", out or "yes", code == 0)
        self.look(case, app, self.versions[1])

    def case_sign_in_and_dock(self, case):
        """What points at the app still has to lead to it."""
        app = self.put(self.versions[0], Path("/Applications"))
        self.offer(self.versions[0])
        self.open(app)
        self.say(case, "starts at sign-in by itself", AGENT.exists())
        tile = {"tile-type": "file-tile", "tile-data": {"file-data": {"_CFURLString": app.as_uri() + "/", "_CFURLStringType": 15}}}
        text = plistlib.dumps(tile, fmt=plistlib.FMT_XML).decode().split('<plist version="1.0">')[1].split("</plist>")[0].strip()
        sh("defaults", "write", "com.apple.dock", "persistent-apps", "-array-add", text)
        sh("killall", "Dock")
        time.sleep(3)
        before = AGENT.read_text() if AGENT.exists() else None
        self.update(case, app, first=False)
        self.say(case, "the sign-in entry is as before", before is None or AGENT.read_text() == before)
        if before:
            first = plistlib.loads(before.encode())["ProgramArguments"][0]
            self.say(case, "it leads to a program", first, Path(first).exists())
        dock = sh("defaults", "read", "com.apple.dock", "persistent-apps")[1]
        self.say(case, "the Dock leads to it", TITLE.replace(" ", "%20") in dock)
        self.shot(case)

    def case_removed(self, case):
        """Someone drags it to the Trash after an update. What stays?"""
        app = self.put(self.versions[0], Path("/Applications"))
        self.update(case, app)
        self.quit(app)
        shutil.rmtree(app)
        self.say(case, "what stays after removing it", self.leftovers())
        size = sh("du", "-sh", CACHE)[1]
        self.say(case, "size of the packages", size)

    def run(self, names):
        every = [n.removeprefix("case_") for n in dir(self) if n.startswith("case_")]
        for name in names or every:
            self.clean()
            try:
                getattr(self, f"case_{name}")(name)
            except Exception as e:  # The other cases still have something to tell.
                self.say(name, "the test itself stopped", f"{type(e).__name__}: {e}", False)
            if DATA.exists():
                shutil.copy(DATA / "warble.log", self.out / f"{name}.log") if (DATA / "warble.log").exists() else None
        self.clean()
        return [f"{c}: {f['what']}" for c, all_ in self.found.items() for f in all_ if f["good"] is False]


if __name__ == "__main__":
    out = Path(sys.argv[2]).resolve()
    out.mkdir(parents=True, exist_ok=True)
    bad = Test(Path(sys.argv[1]).resolve(), out).run(sys.argv[3:])
    print(f"\n{len(bad)} bad" + "".join(f"\n  {b}" for b in bad))
    sys.exit(bool(bad))
