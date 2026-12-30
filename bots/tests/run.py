#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

"""Runs the same tests against all three libraries, by talking to a bot the way Warble does.

    python3 bots/tests/run.py                      all of them
    python3 bots/tests/run.py python javascript    only these
"""

import base64
import json
import queue
import subprocess
import sys
import tempfile
import threading
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
SPEC = json.loads((HERE.parent / "protocol.json").read_text(encoding="utf-8"))
CASES = json.loads((HERE / "cases.json").read_text(encoding="utf-8"))
RUN = {
    "python": [sys.executable, str(HERE / "bot.py")],
    "javascript": ["node", str(HERE / "bot.js")],
    "rust": ["cargo", "run", "--quiet", "--package", "warble-bot", "--example", "test_bot"],
}
PEOPLE = {
    "alice": {"id": "alice", "name": "Alice", "bot": False},
    "bob": {"id": "bob", "name": "Bob", "bot": False},
    "me": {"id": "me", "name": "Bot", "bot": True},
}


def full(d):
    """Puts whole people where a case has only a name."""
    if isinstance(d, list):
        return [full(x) for x in d]
    if not isinstance(d, dict):
        return d
    return {
        k: PEOPLE[v] if k in ("by", "person") else [PEOPLE[p] for p in v] if k == "people" else full(v)
        for k, v in d.items()
    }


def bare(d, shape):
    """Leaves out what is as it would be anyway, since a library may write that or not."""
    out = {}
    for k, v in d.items():
        kind = shape.get(k, [""])[0]
        plain = kind.strip("[]?")
        usual = {"yes": False, "text=text": "text", "text=": "", "yes=true": True}.get(kind)
        if v is None or v == [] or (usual is not None and v == usual):
            continue
        if plain in SPEC["types"]:
            v = [bare(x, SPEC["types"][plain]["fields"]) for x in v]
        elif plain == "bytes":
            v = f"{len(base64.b64decode(v))} bytes"
        out[k] = v
    return out


class Program:
    def __init__(self, command, data, test=False):
        self.p = subprocess.Popen(
            command, cwd=ROOT, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, encoding="utf-8"
        )
        self.said = queue.Queue()
        self.log = []
        self.logged = threading.Event()
        threading.Thread(target=self.read, daemon=True).start()
        threading.Thread(target=self.read_log, daemon=True).start()
        self.send(
            {"type": "hello", "version": 1, "me": PEOPLE["me"], "owner": PEOPLE["bob"], "data": data, "test": test}
        )

    def read(self):
        for line in self.p.stdout:
            self.said.put(json.loads(line))
        self.said.put(None)

    def read_log(self):
        for line in self.p.stderr:
            self.log.append(line)
            self.logged.set()

    def send(self, d):
        self.p.stdin.write(json.dumps(full(d) if d["type"] != "hello" else d, ensure_ascii=False) + "\n")
        self.p.stdin.flush()

    def begin(self):
        for r in ("r1", "r2"):
            room = {"id": r, "name": r, "direct": False, "people": ["alice", "bob", "me"], "voice": []}
            self.send({"type": "room", "room": room})

    def hears(self, seconds=10):
        a = self.said.get(timeout=seconds)
        if a is None:
            raise AssertionError("the program ended")
        return a

    def end(self):
        self.send({"type": "stop"})
        return self.p.wait(timeout=10)


def run(name):
    failed = 0
    with tempfile.TemporaryDirectory() as data:
        p = Program(RUN[name], data)
        for case in CASES:
            p.log.clear()
            try:
                for step in case["steps"]:
                    p = do(p, step, name, data)
                extra = None if p.said.empty() else p.said.get()
                assert extra is None, f"it also did {extra}"
                print(f"{name}: {case['name']}")
            except (AssertionError, OSError, queue.Empty) as e:
                failed += 1
                print(f"{name}: {case['name']} FAILED: {e or 'it did nothing'}\n{''.join(p.log)}")
        code = p.end()
        if code:
            failed += 1
            print(f"{name}: it ended with {code}")
        # In a test, a mistake in one of its functions shows in how it ends.
        p = Program(RUN[name], data, test=True)
        assert p.hears(60)["type"] == "ready"
        p.begin()
        for step in next(c["steps"] for c in CASES if c["name"] == "goes on after a mistake"):
            p = do(p, step, name, data)
        code = p.end()
        print(f"{name}: a mistake shows at the end of a test" + ("" if code == 1 else f" FAILED: it ended with {code}"))
        failed += code != 1
    return failed


def do(p, step, name, data):
    if "restart" in step:
        assert p.end() == 0
        p = Program(RUN[name], data)
        assert p.hears(60)["type"] == "ready"
        p.begin()
    elif "send" in step:
        p.send(step["send"])
    elif "message" in step:
        p.send(
            {
                "type": "message",
                "room": "r1",
                "id": "m1",
                "by": "alice",
                "text": step["message"],
                "files": [],
                "mentioned": step.get("mentioned", False),
                "late": False,
                "at": 1,
            }
        )
    elif "command" in step:
        room = step.get("room", "r1")
        d = {"type": "command", "room": room, "id": "c1", "by": "alice", "name": step["command"]}
        p.send({**d, "values": step["values"]})
    elif "log" in step:
        p.logged.wait(5)
        assert any(step["log"] in line for line in p.log), "nothing in the log"
    else:
        want = step["expect"]
        a = p.hears(300 if want["type"] == "ready" else 10)
        n = a.pop("n", None)
        shape = SPEC["actions"][want["type"]]["fields"]
        got = bare(a, {**shape, "type": ["name"]})
        assert got == bare(want, {**shape, "pcm": [""]}), f"\n  wanted {want}\n  got    {got}"
        if want["type"] == "ready":
            p.begin()
        if "first" in step:
            p.send(step["first"])
        if n is not None:
            p.send({"type": "done", "n": n, **step.get("done", {"id": "x"})})
    return p


if __name__ == "__main__":
    sys.exit(1 if sum(run(n) for n in sys.argv[1:] or RUN) else 0)
