# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

"""A bot that uses every part of the library. cases.json says what it has to do."""

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "python"))

from warble import Bot, Error, Param  # noqa: E402

bot = Bot()


@bot.command(
    "echo",
    "Says it again",
    [
        Param("Text", hint="Something"),
        Param("Times", "number", min=1, max=3, default=2),
        Param("Loud", "yes_no", optional=True),
    ],
)
def echo(c):
    text = " ".join([c.values["Text"]] * c.values["Times"])
    c.reply(text.upper() if c.values["Loud"] else text)


@bot.suggest("echo", "Text")
def suggest(t):
    return [t.text + "a", t.text + "b"]


@bot.command("test who", "Names someone", [Param("Who", "person")])
def who(c):
    c.reply(f"{c.values['Who'].name} {c.values['Who'].id}")


@bot.command("test save", "Saves a file", [Param("What", "file")])
def save(c):
    path = c.room.save_file(c.values["What"], "here.txt")
    c.reply(f"Saved {c.values['What'].name}", files=[path])


@bot.command("test count", "Counts by room")
def count(c):
    c.room.data["count"] = c.room.data.get("count", 0) + 1
    c.reply(str(c.room.data["count"]))


@bot.command("test chat", "Opens a chat")
def chat(c):
    room = bot.chat_with(c.by)
    room.say(f"Only you and me: {room.direct}")


@bot.command("test fail", "Goes wrong")
def fail(c):
    raise RuntimeError("on purpose")


@bot.on("message")
def message(m):
    if m.text == "ask":
        why = [Param("Why", optional=True)]
        id = m.room.ask("Which?", text="Pick one", buttons=["A", "B"], fields=why, to=[m.by])
        m.room.change(id, "Which one?", buttons=["A", "B"], fields=why, open=True)
    elif m.text == "wrong":
        try:
            m.room.edit("nothing", "x")
        except Error as e:
            m.reply(f"It said: {e}")
    elif m.mentioned:
        m.react("👀")


@bot.on("answer")
def answer(a):
    if a.button is None:
        a.room.say(f"{a.by.name} wrote {a.values['Why']}")
    else:
        a.room.close(a.question, why="Done", winner=a.button)


@bot.on("voice_joined")
def voice_joined(v):
    v.room.join_voice(v.side)
    bot.listen()
    bot.play(bytes([1, 0, 255, 255] * 480))


@bot.on("sound")
def sound(s):
    bot.log(f"{s.person.name} {len(s.pcm)} {s.pcm[0]}")


@bot.on("voice_left")
def voice_left(v):
    bot.leave_voice()


bot.run()
