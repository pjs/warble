// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

// @ts-check

/** Rolls dice, such as `/roll 2d6+3`. */

const { randomInt } = require("node:crypto");
const { Bot } = require("./warble.js");

const bot = new Bot();

/** Gives a line about the roll, or nothing if this isn't one. */
function roll(dice) {
  const m = /^(\d{0,3})d(\d{1,4})([+-]\d{1,4})?$/.exec(dice.replaceAll(" ", "").toLowerCase());
  if (!m) return undefined;
  const [count, sides, more] = [Number(m[1] || 1), Number(m[2]), Number(m[3] || 0)];
  if (count < 1 || count > 100 || sides < 1) return undefined;
  const rolls = Array.from({ length: count }, () => randomInt(1, sides + 1));
  let parts = rolls.join(" + ");
  if (more) parts += ` ${more > 0 ? "+" : "-"} ${Math.abs(more)}`;
  const total = rolls.reduce((a, b) => a + b, more);
  return parts === String(total) ? `🎲 **${total}**` : `🎲 ${parts} = **${total}**`;
}

const dice = { name: "Dice", default: "d20", options: ["d6", "2d6", "d20", "4d6+2"] };

bot.command("roll", "Rolls some dice", [dice], (c) =>
  c.reply(roll(c.values.Dice) ?? "That isn't a roll I know. Try d20, 2d6 or 4d6+2"),
);

bot.run();
