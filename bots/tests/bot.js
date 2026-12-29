// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

// @ts-check

/** A bot that uses every part of the library. cases.json says what it has to do. */

const { Bot } = require("../javascript/warble.js");

const bot = new Bot();

/** @type {import("../javascript/warble").Param[]} */
const params = [
  { name: "Text", hint: "Something" },
  { name: "Times", kind: "number", min: 1, max: 3, default: 2 },
  { name: "Loud", kind: "yes_no", optional: true },
];

bot.command("echo", "Says it again", params, (c) => {
  const text = Array(c.values.Times).fill(c.values.Text).join(" ");
  return c.reply(c.values.Loud ? text.toUpperCase() : text);
});

bot.suggest("echo", "Text", (t) => [`${t.text}a`, `${t.text}b`]);

bot.command("test who", "Names someone", [{ name: "Who", kind: "person" }], (c) =>
  c.reply(`${c.values.Who.name} ${c.values.Who.id}`),
);

bot.command("test save", "Saves a file", [{ name: "What", kind: "file" }], async (c) => {
  const path = await c.room.saveFile(c.values.What, "here.txt");
  await c.reply(`Saved ${c.values.What.name}`, { files: [path] });
});

bot.command("test count", "Counts by room", [], (c) => {
  c.room.data.count = (c.room.data.count ?? 0) + 1;
  return c.reply(String(c.room.data.count));
});

bot.command("test chat", "Opens a chat", [], async (c) => {
  const room = await bot.chatWith(c.by);
  await room.say(`Only you and me: ${room.direct ? "True" : "False"}`);
});

bot.command("test fail", "Goes wrong", [], () => {
  throw new Error("on purpose");
});

bot.on("message", async (m) => {
  if (m.text === "ask") {
    const fields = [{ name: "Why", optional: true }];
    const id = await m.room.ask("Which?", { text: "Pick one", buttons: ["A", "B"], fields, to: [m.by] });
    await m.room.change(id, "Which one?", { buttons: ["A", "B"], fields, open: true });
  } else if (m.text === "wrong") {
    await m.room.edit("nothing", "x").catch((e) => m.reply(`It said: ${e.message}`));
  } else if (m.mentioned) {
    await m.react("👀");
  }
});

bot.on("answer", (a) =>
  a.button === undefined
    ? a.room.say(`${a.by.name} wrote ${a.values.Why}`)
    : a.room.close(a.question, { why: "Done", winner: a.button }),
);

bot.on("voice_joined", async (v) => {
  await v.room.joinVoice(v.side);
  await bot.listen(true);
  await bot.play(Uint8Array.from({ length: 1920 }, (_, i) => [1, 0, 255, 255][i % 4]));
});

bot.on("sound", (s) => bot.log(`${s.person.name} ${s.pcm.length} ${s.pcm[0]}`));

bot.on("voice_left", () => bot.leaveVoice());

bot.run();
