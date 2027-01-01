#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

"""Uses the real app the way people do, with two made-up people on one computer: `use.py <program> <folder> <hands>...`.

`hands` is the command that finds and presses things by what they tell screen readers. Pictures and `steps.json` end up in
the folder. It ends with 1 if a step didn't work.
"""

import json
import os
import subprocess
import sys
import tempfile
import time
from pathlib import Path

MAC = sys.platform == "darwin"
WINDOWS = sys.platform == "win32"


class Hands:
    def __init__(self, command):
        self.p = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, encoding="utf-8")

    def __call__(self, do, **more):
        self.p.stdin.write(json.dumps({"do": do, **more}) + "\n")
        self.p.stdin.flush()
        line = self.p.stdout.readline()
        return json.loads(line) if line else {"error": "the hands are gone"}


class Person:
    """One copy of the app with a folder of its own."""

    def __init__(self, name, program, hands, out):
        self.name, self.program, self.hands, self.out = name, program, hands, out
        self.dir = Path(tempfile.mkdtemp(prefix=f"warble-{name}-"))
        self.env = {**os.environ, "WARBLE_DIR": str(self.dir), "WARBLE_INSIDE": "1", "WARBLE_LOG": "1"}
        self.p = None

    def start(self, *args):
        log = open(self.out / f"{self.name}.log", "a")
        began = time.time()
        self.p = subprocess.Popen([self.program, *args], env=self.env, stdout=log, stderr=log)
        seen = self.wait(lambda: self.do("window").get("ok"), 30)
        return round((time.time() - began) * 1000) if seen else None

    def tell(self, *args):
        """Starts a second copy, which hands over what it was given and ends."""
        return subprocess.run([self.program, *args], env=self.env, timeout=30, capture_output=True).returncode == 0

    def do(self, what, **more):
        return self.hands(what, pid=self.p.pid, **more)

    def wait(self, f, secs):
        end = time.time() + secs
        while True:
            if f():
                return True
            if time.time() > end or self.p.poll() is not None:
                return False
            time.sleep(0.05)

    def has(self, name, secs=10, **more):
        return self.wait(lambda: self.do("has", name=name, **more).get("ok"), secs)

    def press(self, name, secs=10, **more):
        return self.wait(lambda: self.do("press", name=name, **more).get("ok"), secs)

    def front(self):
        ok = self.do("front").get("ok")
        time.sleep(0.3)
        return ok

    def write(self, field, text, enter=False):
        ok = self.front() and self.press(field, role="field")
        time.sleep(0.2)
        self.do("type", text=text)
        time.sleep(0.3)
        if enter:
            self.do("key", keys="enter")
        return ok

    def shot(self, name):
        self.front()
        time.sleep(0.6)
        return self.do("shot", path=str(self.out / f"{name}.png")).get("ok")

    def ends(self, secs=20):
        try:
            return self.p.wait(secs) == 0
        except subprocess.TimeoutExpired:
            return False


class Steps:
    def __init__(self, out, people):
        self.out, self.people, self.all = out, people, []

    def __call__(self, what, ok, **more):
        self.all.append({"step": what, "ok": bool(ok), **more})
        print("ok  " if ok else "MISS", what, more or "", flush=True)
        if not ok:
            n = len(self.all)
            for p in self.people:
                if p.p and p.p.poll() is None:
                    (self.out / f"miss-{n}-{p.name}.txt").write_text("\n".join(p.do("tree").get("tree", [])), encoding="utf-8")
            self.people[0].hands("shot", path=str(self.out / f"miss-{n}.png"))
        (self.out / "steps.json").write_text(json.dumps(self.all, indent=1), encoding="utf-8")
        return ok


def set_up(p, step):
    if MAC:
        # Takes everything out of memory that macOS read from the disk, so this start is as the first after switching on.
        subprocess.run(["sudo", "-n", "purge"], check=False)
    step(f"{p.name} starts", ms := p.start(), window_ms=ms)
    step(f"{p.name} sees the first page", p.press("Get started", 20))
    step(f"{p.name} says a name", p.has("What should friends call you?", part=True) and p.write("Name", p.name))
    step(f"{p.name} goes on", p.press("Continue"))
    step(f"{p.name} sees the microphone page", p.has("Say something"))
    p.shot(f"{p.name}-microphone")
    p.press("Continue")
    step(f"{p.name} is done", p.press("Finish") and p.has("New room"))
    if WINDOWS and p.name == "Ada":
        # Windows asks whether others may reach this program. Here, the answer is no, and everything still has to work.
        time.sleep(6)
        p.hands("shot", path=str(p.out / "firewall.png"))
        p.do("key", keys="escape")
        time.sleep(1)
        p.hands("shot", path=str(p.out / "firewall-after.png"))


def chat(a, b, step):
    step("Ada makes a room", a.press("New room") and a.has("Create room"))
    a.front()
    a.do("type", text="Den")
    step("the room is there", a.press("Create room") and a.has("room/", part=True) and a.press("Copy invite"))
    time.sleep(0.5)
    link = a.do("clip").get("text", "").strip()
    step("the invite is on the clipboard", "room/" in link)
    a.do("key", keys="escape")
    began = time.time()
    step("Ben opens the invite", b.tell(link) and b.press("Join room", 20))
    step("Ben is in", b.has("Message Den", 60), ms=round((time.time() - began) * 1000))
    for p in (a, b):
        p.press("Later", 2)
    for p, other, text in ((a, b, "Hello from Ada"), (b, a, "Grüße von Ben 😀")):
        ok = p.write("Message Den", text, enter=True)
        began = time.time()
        step(f"{other.name} reads what {p.name} wrote", ok and other.has(text.split(" 😀")[0], 20, part=True),
             ms=round((time.time() - began) * 1000))
    a.shot("chat-ada")
    b.shot("chat-ben")


def files(a, b, step):
    f = a.dir / "notes from ada.txt"
    f.write_text("Only for a test.\n" * 2000)
    a.front()
    a.press("Message Den", role="field")
    if WINDOWS:
        a.do("files", path=str(f))
    elif MAC:
        subprocess.run(["osascript", "-e", f'set the clipboard to POSIX file "{f}"'], check=True)
    else:
        subprocess.run(["xclip", "-selection", "clipboard", "-t", "text/uri-list"], input=f.as_uri(), text=True, check=True,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    a.do("key", keys="cmd+v")
    step("the file is beside the message", a.has(f.name, part=True))
    a.do("key", keys="enter")
    step("Ben gets the file", b.has(f.name, 20, part=True))
    b.shot("file-ben")


def settings(a, step):
    a.front()
    a.do("key", keys="cmd+,")
    step("the shortcut opens the settings", a.has("Appearance"))
    for page in ("Devices", "General", "Voice", "Screen sharing", "Shortcuts", "Notifications", "Connection", "About", "Appearance"):
        step(f"the page {page}", a.press(page))
        a.shot(f"settings-{page.lower().replace(' ', '-')}")
    for look in ("Dark", "Light"):
        step(f"the look {look}", a.press(look))
        a.shot(f"settings-{look.lower()}")
    a.do("key", keys="escape")
    step("Escape leads back to the room", a.has("Message Den"))
    a.do("key", keys="cmd+k")
    time.sleep(0.5)
    a.do("type", text="Hello")
    step("the search finds the message", a.has("Hello from Ada", part=True))
    a.shot("search")
    a.do("key", keys="escape")


def shortcut(a, step, when, keys, sign, works=True):
    """Presses a shortcut twice while another app is in front, and looks whether it did something and took it back."""
    a.do("elsewhere")
    a.do("key", keys=keys)
    if not works:
        time.sleep(1)
        step(f"{when}: {keys} does nothing", not a.do("has", name=sign).get("ok"))
        return
    on = a.has(sign, 3)
    a.do("key", keys=keys)
    step(f"{when}: {keys} leads to {sign}", on and a.wait(lambda: not a.do("has", name=sign).get("ok"), 3))


def change(a, step, name, keys):
    a.front()
    a.do("key", keys="cmd+,")
    ok = a.press("Shortcuts") and a.press(f"{name}, ", part=True)
    time.sleep(0.3)
    a.do("key", keys=keys)
    time.sleep(0.5)
    step(f"{name} is changed to {keys}", ok)
    a.shot(f"shortcut-{name.lower()}-{keys.split('+')[-1]}")
    a.do("key", keys="escape")


def menus(a, step):
    """The menu bar, which only a Mac has, and the full screen."""
    a.front()
    for line, sign in (("Settings", "Appearance"), ("New room", "Create room")):
        step(f"the menu opens {line}", a.press(line, role="menu") and a.has(sign))
        a.shot(f"menu-{line.lower().replace(' ', '-')}")
        a.do("key", keys="escape")
    step("Escape closed it", a.wait(lambda: not a.do("has", name="Create room").get("ok"), 5))
    state = lambda what: a.do("state").get(what)  # noqa: E731
    # macOS gives this line names of its own.
    full = any(a.press(n, 2, role="menu") for n in ("Full screen", "Enter Full Screen"))
    step("the menu fills the screen", full and a.wait(lambda: state("full"), 10))
    time.sleep(2)
    a.shot("full-screen")
    a.do("key", keys="cmd+ctrl+f")
    step("the keys lead back from the full screen", a.wait(lambda: state("full") is False, 10))
    time.sleep(2)
    a.shot("not-full-screen")
    step("the menu puts the window away", a.press("Minimize", role="menu") and a.wait(lambda: state("small"), 10))
    step("the command shows it again", a.tell() and a.wait(lambda: a.do("window").get("ok"), 10))


def away(a, b, step):
    """What someone sees who does something else while a friend writes."""
    a.do("elsewhere")
    b.write("Message Den", "Are you there, Ada?", enter=True)
    a.do("elsewhere")
    time.sleep(2)
    a.hands("shot", path=str(a.out / "notification.png"))
    step("Ada has the message when coming back", a.front() and a.has("Are you there, Ada?", part=True))


# Where the keys for M and K are on other keyboards, and what is in the place that M has on one for English.
LAYOUTS = {"French": (41, 40), "German": (46, 40), "Russian": (46, 40), "Dvorak": (46, 9)}


def shortcuts(a, step):
    step("Ada joins voice", a.press("Join voice") and a.has("Leave voice"))
    muted, deaf = "Ada Muted", "Ada Deafened"
    shortcut(a, step, "at first", "cmd+shift+m", muted)
    shortcut(a, step, "at first", "cmd+shift+d", deaf)
    change(a, step, "Mute", "cmd+shift+n")
    shortcut(a, step, "after a change", "cmd+shift+n", muted)
    shortcut(a, step, "after a change", "cmd+shift+m", muted, works=False)
    shortcut(a, step, "after a change", "cmd+shift+d", deaf)
    change(a, step, "Deafen", "cmd+shift+k")
    change(a, step, "Mute", "cmd+shift+m")
    shortcut(a, step, "after changing both", "cmd+shift+k", deaf)
    shortcut(a, step, "after changing both", "cmd+shift+m", muted)
    for name, (m, k) in LAYOUTS.items() if MAC else ():
        step(f"the layout {name}", a.do("layout", id=f"com.apple.keylayout.{name}").get("ok"))
        time.sleep(1)
        shortcut(a, step, name, f"cmd+shift+{m}", muted)
        shortcut(a, step, name, f"cmd+shift+{k}", deaf)
        if m != 46:
            shortcut(a, step, name, "cmd+shift+46", muted, works=False)
    if MAC:
        step("back to English", a.do("layout", id="com.apple.keylayout.US").get("ok"))
        time.sleep(1)
    shortcut(a, step, "at the end", "cmd+shift+m", muted)
    a.front()
    a.do("key", keys="cmd+shift+l")
    step("the shortcut leaves voice", a.has("Join voice"))


def sharing(a, step):
    step("Ada joins voice again", a.press("Join voice") and a.has("Leave voice"))
    a.front()
    step("the window for sharing opens", a.press("Share screen") and a.has("Share your screen"))
    time.sleep(3)
    a.shot("sharing")
    notes = [x for x in a.do("tree").get("tree", []) if x.endswith("No speakers")]
    print("  notes about speakers:", notes, flush=True)
    (a.out / "sharing.txt").write_text("\n".join(a.do("tree").get("tree", [])), encoding="utf-8")
    a.do("key", keys="escape")
    step("Ada leaves voice", a.press("Leave voice") and a.has("Join voice"))


def again(a, step):
    step("the quit command is taken", a.tell("quit"))
    step("the app ends", a.ends())
    for n in range(5):
        ms = a.start()
        full = a.has("Message Den", 20)
        step(f"start {n + 2}", ms and full, window_ms=ms)
        if n < 4:
            a.tell("quit")
            a.ends()
    step("the message is still there", a.has("Grüße von Ben", part=True))
    a.shot("opened-again")


def main():
    program, out, hands = sys.argv[1], Path(sys.argv[2]).resolve(), Hands(sys.argv[3:])
    out.mkdir(parents=True, exist_ok=True)
    if MAC:
        print("leave to control:", hands("may"), flush=True)
    # They take a while to get ready, which isn't to count for the app.
    print("the hands are ready after", hands("clip").get("ms"), "ms", flush=True)
    a, b = (Person(n, program, hands, out) for n in ("Ada", "Ben"))
    step = Steps(out, [a, b])
    try:
        for p in (a, b):
            set_up(p, step)
            if not step.all[-1]["ok"]:
                sys.exit(f"{p.name} isn't set up, so there is nothing more to try")
        chat(a, b, step)
        files(a, b, step)
        settings(a, step)
        if MAC:
            menus(a, step)
        away(a, b, step)
        shortcuts(a, step)
        sharing(a, step)
        again(a, step)
        for p in (a, b):
            step(f"{p.name} quits", p.tell("quit") and p.ends())
    finally:
        for p in (a, b):
            if p.p and p.p.poll() is None:
                p.p.kill()
            log = out / f"{p.name}.log"
            for line in log.read_text(errors="replace").splitlines() if log.exists() else ():
                if "first window" in line or "draws the windows" in line or "ERROR" in line or "panic" in line:
                    print(f"  {p.name}: {line}", flush=True)
    bad = [s["step"] for s in step.all if not s["ok"]]
    print(f"{len(step.all) - len(bad)} of {len(step.all)} steps worked")
    sys.exit(bool(bad))


if __name__ == "__main__":
    main()
