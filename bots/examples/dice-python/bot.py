# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

"""Rolls dice, such as `/roll 2d6+3`."""

import random
import re

from warble import Bot, Param

bot = Bot()


def roll(dice):
    """Gives a line about the roll, or nothing if this isn't one."""
    m = re.fullmatch(r"(\d{0,3})d(\d{1,4})([+-]\d{1,4})?", dice.replace(" ", "").lower())
    if not m:
        return None
    count, sides, more = int(m[1] or 1), int(m[2]), int(m[3] or 0)
    if not 1 <= count <= 100 or sides < 1:
        return None
    rolls = [random.randint(1, sides) for _ in range(count)]
    parts = " + ".join(map(str, rolls))
    if more:
        parts += f" {'+' if more > 0 else '-'} {abs(more)}"
    total = sum(rolls) + more
    return f"🎲 **{total}**" if parts == str(total) else f"🎲 {parts} = **{total}**"


@bot.command("roll", "Rolls some dice", [Param("Dice", default="d20", options=["d6", "2d6", "d20", "4d6+2"])])
def on_roll(c):
    c.reply(roll(c.values["Dice"]) or "That isn't a roll I know. Try d20, 2d6 or 4d6+2")


bot.run()
