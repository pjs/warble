# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

"""Asks everyone in a room something, and counts the votes."""

import time

from warble import Bot, Param

bot = Bot()


def close(room, id):
    """Ends a poll and says how it went."""
    poll = room.data["polls"].pop(id)
    votes = list(poll["votes"].values())
    counts = [votes.count(i) for i in range(len(poll["options"]))]
    most = max(counts)
    if most == 0:
        room.close(id, why="Closed, and nobody voted")
        return
    winners = [i for i, n in enumerate(counts) if n == most]
    names = " and ".join(poll["options"][i] for i in winners)
    text = f"{names} with {most} vote{'s' if most > 1 else ''}" + (" each" if len(winners) > 1 else "")
    room.close(id, why=text, winner=winners[0] if len(winners) == 1 else None)
    room.say(f"**{poll['title']}** {text}", reply_to=id)


@bot.command(
    "poll start",
    "Asks everyone here something",
    [
        Param("Question", hint="What do we play on Friday?"),
        Param("Answers", hint="Chess, Go, Mahjong"),
        Param("Ends", "time", optional=True),
    ],
)
def start(c):
    options = list(dict.fromkeys(o.strip() for o in c.values["Answers"].split(",") if o.strip()))
    if not 2 <= len(options) <= 10:
        c.reply("A poll needs two to ten answers, with commas between them")
        return
    title, ends = c.values["Question"], c.values["Ends"]
    id = c.room.ask(title, buttons=options, open=True)
    polls = c.room.data.setdefault("polls", {})
    polls[id] = {"title": title, "options": options, "ends": ends, "by": c.by.id, "votes": {}}


@bot.command("poll end", "Ends your last poll and counts the votes")
def end(c):
    mine = [id for id, p in c.room.data.get("polls", {}).items() if p["by"] == c.by.id]
    if mine:
        close(c.room, mine[-1])
    else:
        c.reply("You have no poll here that is still open")


@bot.on("answer")
def answer(a):
    poll = a.room.data.get("polls", {}).get(a.question)
    if poll and a.button is None:
        poll["votes"].pop(a.by.id, None)
    elif poll:
        poll["votes"][a.by.id] = a.button


@bot.every(10)
def look():
    now = time.time() * 1000
    for room in list(bot.rooms.values()):
        for id, poll in list(room.data.get("polls", {}).items()):
            if poll["ends"] and poll["ends"] <= now:
                close(room, id)


bot.run()
