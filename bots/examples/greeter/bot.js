// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

// @ts-check

/** Welcomes everyone who comes into a room, also those who came while the bot was off. */

const { Bot } = require("./warble.js");

const bot = new Bot();

const USUAL = "Welcome, @{name}! 👋";

bot.on("room", ({ room }) => {
  if (room.direct) return;
  const { data } = room;
  // Whoever is here before the bot needs no welcome.
  const met = data.met ?? room.people.map((p) => p.id);
  const fresh = room.people.filter((p) => !p.bot && !met.includes(p.id));
  data.met = [...met, ...fresh.map((p) => p.id)];
  for (const p of fresh) room.say((data.welcome || USUAL).replaceAll("{name}", p.name));
});

const text = { name: "Text", hint: USUAL, optional: true };

bot.command("welcome", "Changes how new people are welcomed", [text], (c) => {
  const words = c.values.Text;
  c.room.data.welcome = words;
  const now = (words || USUAL).replaceAll("{name}", c.by.name);
  return c.reply(`From now on I say: ${now}`);
});

bot.run();
