#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

"""Updates a real nightly to the next over the web, as people get it: `nightlies.py <downloads> <folder> <hands>`.

`downloads` holds a folder for each of two versions with its disk image. The first one is installed and finds the second by
itself. Does the Keychain ask for the password, and how often? It changes the Mac it runs on, so it is only for one that is
thrown away afterwards.
"""

import re
import sys
import time
from pathlib import Path
from types import SimpleNamespace

import signing
import updates
from updates import sh, until
from use import Hands, Person

updates.ID, updates.TITLE = "io.github.pjs.warble.dev", "Warble Dev"
updates.DATA = updates.HOME / "Library/Application Support/Warble Dev"
updates.CACHE = updates.HOME / "Library/Caches/velopack" / updates.ID
updates.AGENT = updates.HOME / f"Library/LaunchAgents/{updates.ID}.plist"
# These were set to the folder of the test app when the functions were made.
updates.Test.log.__defaults__ = updates.Test.ready.__defaults__ = None
CASE = "nightly"


class Nightlies(updates.Test):
    def log(self, data=None):
        return super().log(updates.DATA)

    def state(self, data=None):
        return super().state(updates.DATA)

    def ready(self, secs=60, data=None):
        return bool(until(lambda: self.state().get("ready"), secs, 1))


def asks():
    return [p for p, c in updates.running("SecurityAgent").items() if "SecurityAgent.bundle" in c]


def local(hands):
    """Answers what macOS asks about the local network, which would cover everything else."""
    for name in ("UserNotificationCenter", "CoreServicesUIAgent"):
        for p in updates.running(name):
            if hands("has", pid=p, name="Don’t Allow").get("ok"):
                return hands("press", pid=p, name="Allow").get("ok")
    return False


def person(t, hands):
    pids = updates.running(f"{updates.TITLE}.app/Contents/MacOS/Warble")
    p = Person.__new__(Person)
    p.name, p.hands, p.out = "Ada", hands, t.out
    p.p = SimpleNamespace(pid=max(pids), poll=lambda: None)
    return p


def main():
    builds, out, hands = Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve(), Hands(sys.argv[3:])
    out.mkdir(parents=True, exist_ok=True)
    signing.keychain(signing.ENTRIES)
    sh("security", "default-keychain", "-d", "user", "-s", signing.ENTRIES)
    t = Nightlies(builds, out)
    say = lambda *a: t.say(CASE, *a)  # noqa: E731
    old, new = t.versions
    app = t.put(old, Path("/Applications"))
    pid, said = t.open(app)
    say("the old version starts", said or pid, bool(pid))
    say("its key is in the Keychain", ok := sh("security", "find-generic-password", "-s", updates.ID)[0] == 0, ok)
    ada = person(t, hands)
    done = (ada.press("Get started", 20) and ada.write("Name", "Ada") and ada.press("Continue") and ada.has("Say something")
            and ada.press("Continue") and ada.press("Finish") and ada.has("New room"))
    say("someone is set up", done, done)
    t.shot("1-old")
    say("the question about the local network is answered", local(hands))
    began = time.time()
    ok = t.ready(45)
    say("seconds until the update is downloaded", round(time.time() - began), ok or None)
    if not ok:
        # Machines here share addresses, and GitHub answers only so many questions of one without signing in.
        say("its log", t.log().splitlines()[-3:])
        t.quit(app)
        t.put(new, Path("/Applications"))
        say("put in place by hand instead", t.version(app))
    t.quit(app)
    sh("open", "-n", app)
    until(lambda: asks() or f"{updates.TITLE} {new} on" in t.log(), 60)
    until(asks, 10)
    asked = asks()
    say("the Keychain asks after the update", bool(asked))
    say("version in place", t.version(app), t.version(app) == new.replace("-dev", ""))
    t.shot("2-first-start-of-the-new-version")
    for n in range(4):
        if not asks():
            break
        pid = asks()[0]
        say("its window", hands("tree", pid=pid).get("tree"))
        local(hands)
        say("the password is filled in", hands("fill", pid=pid, text=signing.WORD))
        time.sleep(0.5)
        pressed = hands("press", pid=pid, name="Always Allow").get("ok")
        if not pressed:
            hands("key", keys="enter")
        say(f"answer {n + 1}", "Always Allow" if pressed else "the Enter key")
        time.sleep(4)
        t.shot(f"3-after-answer-{n + 1}")
    ok = bool(until(lambda: person(t, hands).has("New room", 1), 30))
    say("the new version opens with what was there", ok, ok)
    for n in (1, 2):
        t.quit(app)
        sh("open", "-n", app)
        time.sleep(10)
        say(f"it asks at start {n} after that", bool(asks()), not asks())
        say(f"it is open at start {n} after that", ok := person(t, hands).has("New room", 10), ok)
    t.shot("4-later")
    t.look(CASE, app, new.replace("-dev", ""))
    say("what its log says of the key", [x for x in t.log().splitlines() if re.search("key|password|Keychain|update", x, re.I)][-20:])
    t.stop()
    sys.exit(any(f["good"] is False for f in t.found[CASE]))


if __name__ == "__main__":
    main()
