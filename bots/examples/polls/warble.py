# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

"""Helps to write bots for Warble, in Python 3.9 or later and with nothing else to install.

    from warble import Bot, Param

    bot = Bot()

    @bot.command("roll", "Rolls a die", [Param("sides", "number", min=2, max=100, default=6)])
    def roll(c):
        c.reply(f"You rolled {random.randint(1, c.values['sides'])}")

    bot.run()

One thing happens at a time: while a function of the bot runs, everything else waits. Whatever takes longer than a
moment, such as playing music, belongs in `bot.background`.
"""

from __future__ import annotations

import base64
import dataclasses
import heapq
import json
import os
import queue
import sys
import threading
import time
import traceback
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any


class Error(Exception):
    """Something that Warble couldn't do for the bot, and why."""


class Thing:
    """Anything that Warble tells the bot about."""


class RoomBase(Thing):
    """What a room keeps for the bot."""

    _bot = None
    _kept = None

    @property
    def data(self):
        """Whatever the bot wants to remember about this room: a dict that is still there after a restart.

        It takes what JSON can hold. No other room sees it.
        """
        if self._kept is None:
            self._kept = Kept(self._bot, Path("rooms") / f"{self.id}.json")
        return self._kept.data


class Event(Thing):
    """Something that happened."""


class Answerable(Event):
    """A message, or a command."""

    def reply(self, text, *, files=()):
        """Answers it with a message. Gives its id."""
        return self.room.say(text, reply_to=self, files=files)

    def react(self, emoji, on=True):
        """Reacts to it, or takes it back."""
        return self.room.react(self, emoji, on)


# ---- generated
# This part is written by bots/generate.py. Change protocol.json instead.

VERSION = 1


class RoomActions(RoomBase):
    """What a bot can do in a room."""

    def say(self, text, *, reply_to=None, files=()):
        """Writes a message. Gives its id."""
        return self._bot._do("say", "id", room=self, text=text, reply_to=reply_to, files=files)

    def edit(self, message, text):
        """Changes a message of the bot."""
        return self._bot._do("edit", None, room=self, message=message, text=text)

    def delete(self, message):
        """Deletes a message of the bot."""
        return self._bot._do("delete", None, room=self, message=message)

    def react(self, message, emoji, on=True):
        """Reacts to a message, or takes it back."""
        return self._bot._do("react", None, room=self, message=message, emoji=emoji, on=on)

    def ask(self, title, *, text="", to=(), picture=None, buttons=(), fields=(), open=False, voice=False, watch=None):
        """Posts a question that people answer with buttons or fields. With both, each answer holds the button and
        the fields as they are by then. Gives its id.
        """
        return self._bot._do(
            "ask",
            "id",
            room=self,
            title=title,
            text=text,
            to=to,
            picture=picture,
            buttons=buttons,
            fields=fields,
            open=open,
            voice=voice,
            watch=watch,
        )

    def change(self, question, title, *, text="", buttons=(), fields=(), open=False, voice=False, watch=None):
        """Replaces a question. The answers stay."""
        return self._bot._do(
            "change",
            None,
            room=self,
            question=question,
            title=title,
            text=text,
            buttons=buttons,
            fields=fields,
            open=open,
            voice=voice,
            watch=watch,
        )

    def close(self, question, *, why="", winner=None):
        """Takes no more answers to a question."""
        return self._bot._do("close", None, room=self, question=question, why=why, winner=winner)

    def save_file(self, file, to=None):
        """Saves a file from a message, and fetches it first if it isn't here yet. Gives the path."""
        return self._bot._do("save_file", "path", room=self, file=file, to=to)

    def join_voice(self, side=""):
        """Joins voice, and leaves where the bot was before."""
        return self._bot._do("join_voice", None, room=self, side=side)


@dataclass
class Person(Thing):
    """A person or a bot."""

    #: Stays the same, also when they change their name.
    id: str

    #: What they are called in this room.
    name: str

    #: They are a bot.
    bot: bool = False


@dataclass
class File(Thing):
    """A file that came with a message."""

    #: For `save_file`.
    id: str

    #: Its name, with the ending.
    name: str

    #: How many bytes it has.
    size: int

    #: `picture`, `video`, `sound` or `other`.
    kind: str


@dataclass
class Stream(Thing):
    """Something that someone shows."""

    #: Who shows it.
    person: Person

    #: What it is, such as the name of a game.
    title: str


@dataclass
class Voice(Thing):
    """The voice of a room, or one of its side rooms."""

    #: The name of the side room, or nothing for the room itself.
    side: str

    #: Who is in it.
    people: list[Person] = field(default_factory=list)

    #: What they show.
    streams: list[Stream] = field(default_factory=list)


@dataclass
class Room(RoomActions):
    """A room the bot is in, or its chat with one person."""

    #: Stays the same, also when the room gets a new name.
    id: str

    #: The room's name, or the person's.
    name: str

    #: It is a chat with one person.
    direct: bool = False

    #: Everyone in it, the bot too.
    people: list[Person] = field(default_factory=list)

    #: Who is in voice, with the room itself first.
    voice: list[Voice] = field(default_factory=list)


@dataclass
class Param(Thing):
    """Something a command or a question asks for."""

    #: What people see above the field, and the name of its value.
    name: str

    #: `text`, `number`, `yes_no`, `choice`, `person`, `file` or `time`.
    kind: str = "text"

    #: Shown in the field while it is empty.
    hint: str | None = None

    #: What to choose from, or what to suggest for a text.
    options: list[str] = field(default_factory=list)

    #: The smallest number it takes.
    min: int | None = None

    #: The largest number it takes.
    max: int | None = None

    #: What it is if nobody changes it.
    default: Any | None = None

    #: It can stay empty.
    optional: bool = False

    #: Warble asks the bot for suggestions while someone types.
    suggests: bool = False


@dataclass
class Command(Thing):
    """A command people can use."""

    #: Without the slash. Related ones share their first word, as in `music play`.
    name: str

    #: What it does, in a few words.
    about: str = ""

    #: What it asks for.
    params: list[Param] = field(default_factory=list)


@dataclass
class HelloEvent(Event):
    """The first thing a program hears."""

    #: The version of this list of messages.
    version: int

    #: The bot itself.
    me: Person

    #: Whose bot it is.
    owner: Person

    #: The folder for whatever the bot wants to keep.
    data: str

    #: It runs in a pretend room, for a test.
    test: bool = False


@dataclass
class RoomEvent(Event):
    """How a room is now. It comes for every room at the start, and again whenever something about it changes."""

    #: The room.
    room: Room


@dataclass
class RoomGoneEvent(Event):
    """The bot isn't in this room any more."""

    #: The room.
    room: Room


@dataclass
class MessageEvent(Answerable):
    """Someone wrote something."""

    #: Where.
    room: Room

    #: For replies, reactions and the like.
    id: str

    #: Who wrote it.
    by: Person

    #: What they wrote.
    text: str

    #: When it was written.
    at: int

    #: The message it answers.
    reply_to: str | None = None

    #: What came with it.
    files: list[File] = field(default_factory=list)

    #: It mentions the bot, answers it, or is in a chat with only the bot.
    mentioned: bool = False

    #: It was written a while ago, while the bot was away.
    late: bool = False


@dataclass
class EditedEvent(Event):
    """Someone changed a message of theirs."""

    #: Where.
    room: Room

    #: The message.
    id: str

    #: Who wrote it.
    by: Person

    #: What it says now.
    text: str


@dataclass
class DeletedEvent(Event):
    """Messages were deleted."""

    #: Where.
    room: Room

    #: The messages.
    ids: list[str] = field(default_factory=list)


@dataclass
class ReactionEvent(Event):
    """Someone reacted to a message, or took it back."""

    #: Where.
    room: Room

    #: To what.
    message: str

    #: Who.
    by: Person

    #: With what.
    emoji: str

    #: They took it back if this is false.
    on: bool = False


@dataclass
class CommandEvent(Answerable):
    """Someone used one of the bot's commands. Warble has checked the values already."""

    #: Where.
    room: Room

    #: The message with the command, for a reply.
    id: str

    #: Who used it.
    by: Person

    #: Which one.
    name: str

    #: What they filled in. A person is a `Person`, a file is a `File`, and a time is a number.
    values: dict[str, Any] = field(default_factory=dict)


@dataclass
class AnswerEvent(Event):
    """Someone answered a question of the bot, changed their answer, or took it back."""

    #: Where.
    room: Room

    #: Which one.
    question: str

    #: Who.
    by: Person

    #: The button they pressed, counted from 0, or nothing if they pressed none.
    button: int | None = None

    #: What they filled in.
    values: dict[str, Any] = field(default_factory=dict)

    #: They took their answer back if this is false.
    on: bool = False


@dataclass
class TypingEvent(Event):
    """Someone fills in a field that suggests something. Answer with `suggest`."""

    #: To be repeated in the answer.
    id: int

    #: Where.
    room: Room

    #: Who.
    by: Person

    #: For which command.
    command: str

    #: In which field.
    param: str

    #: What it says so far.
    text: str


@dataclass
class JoinedEvent(Event):
    """Someone else came into a room."""

    #: Which one.
    room: Room

    #: Who.
    person: Person


@dataclass
class LeftEvent(Event):
    """Someone left a room, or was removed."""

    #: Which one.
    room: Room

    #: Who.
    person: Person


@dataclass
class VoiceJoinedEvent(Event):
    """Someone else joined voice."""

    #: Where.
    room: Room

    #: In which side room, or nothing for the room itself.
    side: str

    #: Who.
    person: Person


@dataclass
class VoiceLeftEvent(Event):
    """Someone else left voice."""

    #: Where.
    room: Room

    #: In which side room, or nothing for the room itself.
    side: str

    #: Who.
    person: Person


@dataclass
class StreamStartedEvent(Event):
    """Someone shows something."""

    #: Where.
    room: Room

    #: What.
    stream: Stream


@dataclass
class StreamEndedEvent(Event):
    """Someone stopped showing something."""

    #: Where.
    room: Room

    #: Who.
    person: Person


@dataclass
class CallEvent(Event):
    """Someone calls the bot back after it called them. Pick up by joining voice in their chat, or `decline`."""

    #: The chat with them.
    room: Room

    #: Who.
    by: Person


@dataclass
class SoundEvent(Event):
    """10 ms of what one person says, or of what they show. It comes only after `listen`, and only while there is
    something to hear.
    """

    #: Whose it is.
    person: Person

    #: When it was heard.
    at: int

    #: 48,000 samples a second, two channels, 16 bits, little-endian.
    pcm: bytes

    #: It is the sound of their stream, not their voice.
    stream: bool = False


@dataclass
class VideoEvent(Event):
    """One picture of a stream the bot watches, as it was encoded."""

    #: Whose stream it is.
    person: Person

    #: Milliseconds since the stream began.
    at: int

    #: `h264`.
    codec: str

    #: In pixels.
    width: int

    #: In pixels.
    height: int

    #: The encoded picture.
    data: bytes

    #: It needs none of the pictures before it.
    key: bool = False


@dataclass
class VoiceEndedEvent(Event):
    """The bot isn't in voice any more."""


@dataclass
class DoneEvent(Event):
    """What came of an action that had a number, `n`, in it."""

    #: The number.
    n: int

    #: The new message, question or chat.
    id: str | None = None

    #: Where the file is.
    path: str | None = None

    #: Why it didn't work.
    error: str | None = None


@dataclass
class StopEvent(Event):
    """The bot was turned off. The program has a few seconds to end."""


TYPES = {
    "Person": Person,
    "File": File,
    "Stream": Stream,
    "Voice": Voice,
    "Room": Room,
    "Param": Param,
    "Command": Command,
}

EVENTS = {
    "hello": HelloEvent,
    "room": RoomEvent,
    "room_gone": RoomGoneEvent,
    "message": MessageEvent,
    "edited": EditedEvent,
    "deleted": DeletedEvent,
    "reaction": ReactionEvent,
    "command": CommandEvent,
    "answer": AnswerEvent,
    "typing": TypingEvent,
    "joined": JoinedEvent,
    "left": LeftEvent,
    "voice_joined": VoiceJoinedEvent,
    "voice_left": VoiceLeftEvent,
    "stream_started": StreamStartedEvent,
    "stream_ended": StreamEndedEvent,
    "call": CallEvent,
    "sound": SoundEvent,
    "video": VideoEvent,
    "voice_ended": VoiceEndedEvent,
    "done": DoneEvent,
    "stop": StopEvent,
}


class Actions:
    """What a bot can do anywhere."""

    def chat_with(self, person):
        """Opens the chat with someone the bot shares a room with. Gives the room."""
        return self._do("chat_with", "room", person=person)

    def leave_voice(self):
        """Leaves voice."""
        return self._do("leave_voice", None)

    def decline(self, person):
        """Doesn't pick up when someone calls."""
        return self._do("decline", None, person=person)

    def play(self, pcm):
        """Plays sound in voice, after what is still to be played."""
        return self._do("play", None, pcm=pcm)

    def stop_playing(self):
        """Drops what is still to be played."""
        return self._do("stop_playing", None)

    def listen(self, on=True):
        """Starts or stops the `sound` events while the bot is in voice."""
        return self._do("listen", None, on=on)

    def watch(self, person, on=True):
        """Starts or stops the `video` events of someone's stream."""
        return self._do("watch", None, person=person, on=on)

    def status(self, text):
        """Sets the note on the bot's card."""
        return self._do("status", None, text=text)

    def log(self, text):
        """Writes a line to the bot's log, which its owner can read."""
        return self._do("log", None, text=text)


# ---- end of the generated part


class Kept:
    """A dict in a file."""

    def __init__(self, bot, name):
        if bot._data is None:
            raise Error("data can be used once the bot runs")
        self.path = bot._data / name
        try:
            self.old = self.path.read_text(encoding="utf-8")
        except FileNotFoundError:
            self.old = "{}"
        self.data = json.loads(self.old)
        bot._all_kept.append(self)

    def save(self):
        new = json.dumps(self.data, ensure_ascii=False, indent=1)
        if new == self.old:
            return
        self.path.parent.mkdir(parents=True, exist_ok=True)
        # The old file stays whole if this goes wrong halfway.
        part = self.path.with_suffix(".part")
        part.write_text(new, encoding="utf-8")
        os.replace(part, self.path)
        self.old = new


class Bot(Actions):
    """The bot. Give it commands and functions for events, then call `run`."""

    def __init__(self):
        #: The bot itself, as a `Person`.
        self.me = None
        #: Whose bot it is.
        self.owner = None
        #: It runs in a pretend room, for a test.
        self.test = False
        self._failed = False
        #: The rooms the bot is in and its chats with single people, by their ids.
        self.rooms = {}
        self._commands = {}
        self._events = {}
        self._suggests = {}
        self._jobs = queue.Queue()
        self._timers = []
        self._waits = {}
        self._lock = threading.Lock()
        self._save_lock = threading.Lock()
        self._n = 0
        self._data = None
        self._kept = None
        self._all_kept = []
        self._out = None

    @property
    def data(self):
        """Like `room.data`, for what belongs to no room."""
        if self._kept is None:
            self._kept = Kept(self, "bot.json")
        return self._kept.data

    @property
    def folder(self):
        """The folder for whatever else the bot wants to keep, as a `Path`."""
        return self._data

    # ---- what the bot does when ----

    def command(self, name, about="", params=()):
        """The function below this is called with a `CommandEvent` when someone uses the command."""

        def add(f):
            self._commands[name] = (Command(name, about, list(params)), f)
            return f

        return add

    def suggest(self, command, param):
        """The function below this gives a list of suggestions for a field. Its `Param` needs `suggests=True`."""

        def add(f):
            self._suggests[command, param] = f
            return f

        return add

    def on(self, name):
        """The function below this is called whenever something happens, such as "message" or "voice_joined"."""
        if name not in EVENTS:
            raise ValueError(f"there is no event named {name}")

        def add(f):
            self._events.setdefault(name, []).append(f)
            return f

        return add

    def every(self, seconds):
        """The function below this is called over and over, with so many seconds in between."""

        def add(f):
            heapq.heappush(self._timers, (time.monotonic() + seconds, len(self._timers), seconds, f))
            return f

        return add

    def background(self, f, *args):
        """Calls a function while other things go on."""

        def work():
            self._call(f, *args)

        threading.Thread(target=work, daemon=True).start()

    # ---- running ----

    def run(self):
        """Runs the bot until Warble stops it."""
        if sys.stdin is None or sys.stdin.isatty():
            sys.exit("Warble has to start this. Turn the bot on in Warble, or try it with: warble bot test")
        # What the bot prints goes to its log.
        self._out = sys.stdout.buffer
        sys.stdout = sys.stderr
        commands = []
        for name, (c, _) in self._commands.items():
            for p in c.params:
                p.suggests = p.suggests or (name, p.name) in self._suggests
            commands.append(c)
        self._write({"type": "ready", "commands": commands})
        threading.Thread(target=self._read, daemon=True).start()
        while True:
            wait = max(0, self._timers[0][0] - time.monotonic()) if self._timers else None
            try:
                e = self._jobs.get(timeout=wait)
            except queue.Empty:
                _, n, seconds, f = heapq.heappop(self._timers)
                self._call(f)
                heapq.heappush(self._timers, (time.monotonic() + seconds, n, seconds, f))
                continue
            if e is None:
                self._save()
                # A test ends well only if everything in it did.
                if self.test and self._failed:
                    sys.exit(1)
                return
            self._happens(e)

    def _read(self):
        for line in sys.stdin.buffer:
            d = json.loads(line)
            if d["type"] == "done":
                wait = self._waits.pop(d["n"], None)
                if wait:
                    wait.put(d)
            else:
                # A function that waits for something may need to know this already.
                if d["type"] == "hello":
                    self._data = Path(d["data"])
                    self.me, self.owner = (_make(Person, d[k], self) for k in ("me", "owner"))
                    self.test = d["test"]
                elif d["type"] == "room":
                    self._room(d["room"])
                self._jobs.put(d)
                # Python can't end while something still reads.
                if d["type"] == "stop":
                    break
        self._jobs.put(None)

    def _happens(self, d):
        name = d["type"]
        if name not in EVENTS:
            return
        if name == "room":
            d["room"] = d["room"]["id"]
        e = _make(EVENTS[name], d, self)
        if name == "room_gone":
            self.rooms.pop(e.room.id, None)
        for f in self._events.get(name, ()):
            self._call(f, e, save=name not in ("sound", "video"))
        if name == "command" and e.name in self._commands:
            c, f = self._commands[e.name]
            for p in c.params:
                kind = {"person": Person, "file": File}.get(p.kind)
                if kind and e.values.get(p.name):
                    e.values[p.name] = _make(kind, e.values[p.name], self)
            if not self._call(f, e):
                self._call(e.reply, "That didn't work. The bot's owner can see why in its log.")
        elif name == "typing":
            f = self._suggests.get((e.command, e.param))
            options = []
            self._call(lambda: options.extend(f(e) if f else []))
            self._write({"type": "suggest", "id": e.id, "options": [str(o) for o in options]})

    def _room(self, d):
        """The same room stays the same object, so the bot can hold on to it."""
        new = _make(Room, d, self)
        old = self.rooms.setdefault(new.id, new)
        for f in dataclasses.fields(Room):
            setattr(old, f.name, getattr(new, f.name))

    def _call(self, f, *args, save=True):
        """Calls a function of the bot. What goes wrong in it goes to the log."""
        try:
            f(*args)
            if save:
                self._save()
            return True
        except Exception:
            traceback.print_exc()
            self._failed = True
            return False

    def _save(self):
        with self._save_lock:
            for k in self._all_kept:
                k.save()

    def _write(self, d):
        line = json.dumps(_plain(d), ensure_ascii=False).encode() + b"\n"
        with self._lock:
            self._out.write(line)
            self._out.flush()

    def _do(self, action, gives, **values):
        """Has Warble do something, and waits until it has."""
        if self._out is None:
            raise Error("the bot doesn't run yet")
        wait = queue.Queue()
        with self._lock:
            self._n += 1
            n = self._n
        self._waits[n] = wait
        self._write({"type": action, "n": n, **values})
        d = wait.get()
        if d.get("error"):
            raise Error(d["error"])
        if gives == "room":
            return self.rooms.get(d["id"]) or self._lost(d["id"])
        return d.get(gives) if gives else None

    def _lost(self, id):
        """A room that Warble hasn't told more about."""
        room = Room(id, "", "", [])
        room._bot = self
        return room


def _make(cls, d, bot):
    """Makes a `cls` of what Warble said, by the types its fields have."""
    thing = cls(**{f.name: _read(f.type, d.get(f.name), bot) for f in dataclasses.fields(cls) if f.name in d})
    thing._bot = bot
    return thing


def _read(kind, v, bot):
    if v is None:
        return None
    if kind.startswith("list["):
        return [_read(kind[5:-1], x, bot) for x in v]
    kind = kind.split(" | ")[0]
    if kind == "Room" and isinstance(v, str):
        return bot.rooms.get(v) or bot._lost(v)
    if kind in TYPES:
        return _make(TYPES[kind], v, bot)
    return base64.b64decode(v) if kind == "bytes" else v


def _plain(v):
    """What goes to Warble: ids instead of rooms, people and messages, and nothing that is empty."""
    if isinstance(v, (Param, Command)):
        v = {f.name: getattr(v, f.name) for f in dataclasses.fields(v)}
    elif isinstance(v, Thing):
        return v.id
    if isinstance(v, dict):
        return {k: _plain(x) for k, x in v.items() if x is not None and not (isinstance(x, (list, tuple)) and not x)}
    if isinstance(v, (list, tuple)):
        return [_plain(x) for x in v]
    if isinstance(v, (bytes, bytearray, memoryview)):
        return base64.b64encode(v).decode()
    return str(v) if isinstance(v, Path) else v
