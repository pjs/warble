#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

"""Puts old and new versions of Warble into one room: `versions.py <new peer> <old peer>...`.

Friends never update at the same moment, so everything has to work between a new version and the ones that people have.
A peer is `crates/warble-core/examples/peer.rs`, built from the source of its version. First the new version does
everything there is with each of the older ones, in both directions. Then one of each are in a room together and go on
talking while they update one after another, some of them killed in the middle of it.
"""

import json
import os
import queue
import random
import socket
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

FOLDER = Path(tempfile.mkdtemp(prefix="warble-versions-"))


class Wrong(Exception):
    pass


class Peer:
    """Someone with one version of Warble, in a process of its own."""

    everyone = []
    dht = None

    def __init__(self, name, program, words=None):
        self.name, self.program = name, program
        self.log = FOLDER / f"{len(Peer.everyone)}-{name}.log"
        Peer.everyone.append(self)
        self.folder = None
        self.start(PEER_LINK=words)

    def start(self, **more):
        env = {"PEER": self.name, "PEER_DHT": Peer.dht, "PEER_DIR": self.folder, "TMPDIR": str(FOLDER), **more}
        env = {**os.environ, "WARBLE_LOG": "warble_core=debug,warble_net=debug", **{k: v for k, v in env.items() if v}}
        self.lines = queue.Queue()
        with open(self.log, "a") as log:
            self.process = subprocess.Popen(
                [self.program], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=log, text=True, env=env
            )
        threading.Thread(target=self.listen, args=(self.process, self.lines), daemon=True).start()
        first = self.answer(100)
        self.folder, self.digits = first["dir"], first["digits"]
        if not self.digits:
            self.know()

    def know(self):
        until(f"{self} is someone", lambda: self.do("me"))
        me = self.do("me")
        self.id, self.device = me["id"], me["device"]

    @staticmethod
    def listen(process, lines):
        for line in process.stdout:
            if line.startswith("> "):
                lines.put(line[2:])
        lines.put(None)

    def __str__(self):
        return f"{self.name} ({Path(self.program).name})"

    def ask(self, do, **more):
        self.process.stdin.write(json.dumps({"do": do, **more}) + "\n")
        self.process.stdin.flush()

    def answer(self, seconds=60):
        try:
            line = self.lines.get(timeout=seconds)
        except queue.Empty:
            raise Wrong(f"{self} doesn't answer") from None
        if line is None:
            raise Wrong(f"{self} ended: {self.log.read_text()[-2000:]}")
        return json.loads(line)

    def do(self, what, **more):
        self.ask(what, **more)
        return self.answer()

    def looks(self, chat):
        return self.do("looks", chat=chat)

    def reads(self, chat):
        return {m["text"]: m for m in self.looks(chat)["messages"]}

    def stop(self):
        self.do("stop")
        self.process.wait(30)

    def kill(self):
        self.process.kill()
        self.process.wait()

    def update(self, program, kill=False):
        self.kill() if kill else self.stop()
        self.program = program
        self.start()


def until(what, true, seconds=45):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        try:
            if true():
                return
        except (KeyError, TypeError):  # It isn't there yet.
            pass
        time.sleep(0.1)
    raise Wrong(f"in vain: {what}")


def same(peers, chat):
    """Nothing may be lost, doubled or read in another way by anyone."""

    def seen(p):
        return [{**m, "waits": False} for m in p.looks(chat)["messages"]]

    until(f"{names(peers)} see the same", lambda: all(seen(p) == seen(peers[0]) for p in peers))


def names(peers):
    return ", ".join(map(str, peers))


count = 0


def talk(peers, chat):
    """Everyone says something, and everyone reads it."""
    global count
    count += 1
    texts = [f"{count} by {p.name}" for p in peers]
    for p, text in zip(peers, texts):
        p.do("say", chat=chat, text=text)
    for p in peers:
        until(f"{p} reads what {names(peers)} say", lambda: set(texts) <= set(p.reads(chat)))


def enter(newcomer, by, chat):
    newcomer.do("join", link=by.do("invite", chat=chat))
    until(f"{newcomer} comes in through {by}", lambda: newcomer.looks(chat)["ready"])


def call(peers, chat):
    """Everyone hears everyone else, and sees what they share."""
    for p in peers:
        p.do("voice", chat=chat)
    until(f"{names(peers)} are in one call", lambda: all(p.do("heard")["call"] == len(peers) for p in peers))

    def hear():
        for p in peers:
            p.do("heard")
        for p in peers:
            p.ask("speak")
        for p in peers:
            p.answer()
        time.sleep(0.3)
        heard = [(p, p.do("heard")["sounds"]) for p in peers]
        return all(all(h.get(q.device, 0) > 40 for q in peers if q is not p) for p, h in heard)

    until(f"{names(peers)} hear each other", hear)


def streams(peers, chat):
    for p in peers:
        others = [q for q in peers if q is not p]
        p.do("show")
        for q in others:
            until(f"{q} hears that {p} shares something", lambda: q.looks(chat)["voice"][p.id])
            q.do("watch", who=p.id)
            q.do("heard")

        def film():
            p.do("film")
            time.sleep(0.5)
            return all(q.do("heard")["pictures"].get(p.device, 0) > 20 for q in others)

        until(f"{names(others)} see the stream of {p}", film)
        p.do("show", yes=False)


def message(p, q, chat):
    """Everything that can happen to a message."""
    p.do("say", chat=chat, text=f"first by {p.name}")
    p.do("say", chat=chat, text=f"gone by {p.name}")
    until(f"{q} reads what {p} says", lambda: f"gone by {p.name}" in q.reads(chat))
    mine, gone = (q.reads(chat)[f"{t} by {p.name}"]["id"] for t in ("first", "gone"))
    q.do("react", chat=chat, of=mine, emoji="👍")
    q.do("say", chat=chat, text=f"answer to {p.name}", re=mine)
    p.do("edit", chat=chat, of=mine, text=f"changed by {p.name}")
    p.do("delete", chat=chat, of=gone)
    for x in (p, q):

        def right():
            all_ = x.reads(chat)
            m = all_[f"changed by {p.name}"]
            return (
                m["edited"]
                and m["reactions"] == [["👍", q.id]]
                and all_[f"answer to {p.name}"]["re"] == mine
                and not {f"first by {p.name}", f"gone by {p.name}"} & set(all_)
            )

        until(f"{x} sees what became of the messages of {p}", right)
    for size in (5_000, 2_000_000):
        file = FOLDER / f"{len(Peer.everyone)} {size} {p.name}"
        copy = file.with_suffix(".copy")
        file.write_bytes(random.randbytes(size))
        p.do("say", chat=chat, text=f"{size} bytes by {p.name}", file=str(file))
        until(f"{q} hears of the file", lambda: q.reads(chat)[f"{size} bytes by {p.name}"]["files"])
        q.do("save", chat=chat, name=file.name, to=str(copy))
        until(f"{q} gets {size} bytes from {p}", lambda: copy.exists() and copy.read_bytes() == file.read_bytes())


def second(p, program):
    """Another device of someone, which has another version."""
    new = Peer(f"{p.name}'s other one", program, p.do("link"))
    if not new.digits.replace(" ", "").isdigit():
        raise Wrong(f"{new} can't be linked to {p}: {new.digits}")
    p.do("digits", digits=new.digits)
    new.know()
    return new


def free_port():
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
        s.bind(("0.0.0.0", 0))
        return s.getsockname()[1]


def pair(one, two):
    """Everything that two versions do with each other. The first one makes the room."""
    ann, bob = Peer("Ann", one), Peer("Bob", two)
    chat = ann.do("make", name="Lounge")
    talk([ann], chat)
    enter(bob, ann, chat)
    talk([ann, bob], chat)
    message(ann, bob, chat)
    message(bob, ann, chat)
    bob.do("nick", chat=chat, name="Bobby")
    until("the name is there", lambda: ann.looks(chat)["nicks"][bob.id] == "Bobby")
    same([ann, bob], chat)
    call([ann, bob], chat)
    streams([ann, bob], chat)
    for p in (ann, bob):
        p.do("voice", yes=False)

    # Someone comes through the other version, reads what was said, and is removed again, so there are new keys.
    for by, program in ((bob, one), (ann, two)):
        cid = Peer("Cid", program)
        enter(cid, by, chat)
        talk([ann, bob, cid], chat)
        same([ann, bob, cid], chat)
        ann.do("remove", chat=chat, who=cid.id)
        until("the third one is out", lambda: all(len(p.looks(chat)["members"]) == 2 for p in (ann, bob)))
        until("they know it", lambda: not cid.looks(chat)["ready"])
        talk([ann, bob], chat)
        if f"{count} by Ann" in cid.reads(chat):
            raise Wrong(f"{cid} was removed and goes on reading")
        cid.stop()

    devices = [second(ann, two), second(bob, one)]
    talk([ann, bob, *devices], chat)
    same([ann, bob, *devices], chat)

    ann.do("direct", who=bob.id)
    until("there is a chat of two", lambda: len(ann.do("chats")) > 1)
    for other in set(ann.do("chats")) - {chat}:
        ann.do("say", chat=other, text="only for you")
    until(
        f"{bob} gets a direct message from {ann}",
        lambda: any("only for you" in bob.reads(c) for c in bob.do("chats")),
    )

    # Both are away and come back elsewhere, so only the DHT leads from one to the other.
    for p in devices:
        p.stop()
    bob.stop()
    talk([ann], chat)
    ann.stop()
    ann.start(PEER_PORT=str(free_port()))
    bob.start(PEER_PORT=str(free_port()))
    talk([ann, bob], chat)
    same([ann, bob], chat)
    for p in (ann, bob):
        p.stop()


def group(new, programs, seed):
    """Everyone updates while the others go on."""
    chance = random.Random(seed)
    peers = [Peer(f"P{i}", p) for i, p in enumerate(programs)]
    chat = peers[0].do("make", name="Everyone")
    for i, p in enumerate(peers[1:], 1):
        enter(p, chance.choice(peers[:i]), chat)
        talk(peers[: i + 1], chat)
    call(peers, chat)
    for p in chance.sample(peers, len(peers)):
        if p.program == new:
            continue
        rest = [q for q in peers if q is not p]
        kill = chance.random() < 0.5
        print(f"  {p} {'is killed' if kill else 'stops'} and updates", flush=True)
        talk(peers, chat)
        p.update(new, kill)
        talk(rest, chat)
        talk(peers, chat)
        same(peers, chat)
        call(peers, chat)
    until("nothing waits", lambda: not any(m["waits"] for p in peers for m in p.looks(chat)["messages"]))
    for p in peers:
        p.stop()


def panics():
    for p in Peer.everyone:
        for line in p.log.read_text().splitlines():
            if "panicked at" in line:
                yield f"{p}: {line}"


def main(new, *old):
    dht = subprocess.Popen([new], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
    Peer.dht = ",".join(json.loads(dht.stdout.readline().removeprefix("> ")))
    tries = [(f"{Path(a).name} with {Path(b).name}", pair, (a, b)) for o in old for a, b in ((o, new), (new, o))]
    tries += [(f"Everyone updates, {seed}", group, (new, [*old, *old, new][:6], seed)) for seed in range(3)]
    bad = []
    for what, f, args in tries:
        print(what, flush=True)
        try:
            f(*args)
        except (Wrong, OSError) as e:
            print(f"::error::{what}: {e}", flush=True)
            bad.append(what)
        for p in Peer.everyone:
            p.process.kill()
    dht.kill()
    for line in panics():
        print(f"::error::{line}")
        bad.append(line)
    print(f"{len(tries)} tries, {len(bad)} went wrong. The logs are in {FOLDER}")
    return bool(bad)


if __name__ == "__main__":
    if len(sys.argv) < 3:
        sys.exit(__doc__)
    sys.exit(main(*(str(Path(p).resolve()) for p in sys.argv[1:])))
