// @ts-check
const { Bot } = require("./warble.js");

const bot = new Bot();

const from = { name: "From", kind: "text", hint: "pizza, noodles, soup" };

bot.command("pick", "Picks one of several things", [from], (c) => {
  const options = c.values.From.split(",").map((o) => o.trim()).filter(Boolean);
  const one = options[Math.floor(Math.random() * options.length)];
  return c.reply(one ? `I pick ${one}` : "There is nothing to pick from");
});

bot.on("message", (m) => {
  // This is every message in the bot's rooms, so it only answers those that are meant for it.
  if (!m.mentioned || m.late) return;
  m.room.data.greeted = (m.room.data.greeted ?? 0) + 1;
  return m.reply(`Hello, ${m.by.name}! That makes ${m.room.data.greeted} in here so far.`);
});

bot.run();
