// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

/**
 * Helps to write bots for Warble, in Node.js 18 or later and with nothing else to install.
 *
 *     const { Bot } = require("./warble.js");
 *
 *     const bot = new Bot();
 *     const sides = { name: "sides", kind: "number", min: 2, max: 100, default: 6 };
 *
 *     bot.command("roll", "Rolls a die", [sides], (c) =>
 *       c.reply(`You rolled ${1 + Math.floor(Math.random() * c.values.sides)}`),
 *     );
 *
 *     bot.run();
 *
 * Everything the bot does is a promise, which fails with a `WarbleError` if Warble couldn't do it.
 */

"use strict";

const fs = require("node:fs");
const path = require("node:path");
const readline = require("node:readline");

/** Something that Warble couldn't do for the bot, and why. */
class WarbleError extends Error {
  name = "WarbleError";
}

/** What a room keeps for the bot. */
class RoomBase {
  #kept;

  constructor(bot) {
    Object.defineProperty(this, "_bot", { value: bot });
  }

  get data() {
    this.#kept ??= new Kept(this._bot, path.join("rooms", `${this.id}.json`));
    return this.#kept.data;
  }
}

// ---- generated
// This part is written by bots/generate.py. Change protocol.json instead.

const VERSION = 1;

// Which parts of a message are more than plain values.
const SHAPES = {
  Stream: { person: "Person" },
  Voice: { people: "Person", streams: "Stream" },
  Room: { people: "Person", voice: "Voice" },
  Command: { params: "Param" },
  hello: { me: "Person", owner: "Person" },
  room: { room: "Room" },
  room_gone: { room: "room" },
  message: { room: "room", by: "Person", files: "File" },
  edited: { room: "room", by: "Person" },
  deleted: { room: "room" },
  reaction: { room: "room", by: "Person" },
  command: { room: "room", by: "Person" },
  answer: { room: "room", by: "Person" },
  typing: { room: "room", by: "Person" },
  joined: { room: "room", person: "Person" },
  left: { room: "room", person: "Person" },
  voice_joined: { room: "room", person: "Person" },
  voice_left: { room: "room", person: "Person" },
  stream_started: { room: "room", stream: "Stream" },
  stream_ended: { room: "room", person: "Person" },
  call: { room: "room", by: "Person" },
  sound: { person: "Person", pcm: "bytes" },
  video: { person: "Person", data: "bytes" },
};

class RoomActions extends RoomBase {
  say(text, more = {}) {
    return this._bot._do("say", "id", { room: this, text, ...more });
  }

  edit(message, text) {
    return this._bot._do("edit", null, { room: this, message, text });
  }

  delete(message) {
    return this._bot._do("delete", null, { room: this, message });
  }

  react(message, emoji, on = true) {
    return this._bot._do("react", null, { room: this, message, emoji, on });
  }

  ask(title, more = {}) {
    return this._bot._do("ask", "id", { room: this, title, ...more });
  }

  change(question, title, more = {}) {
    return this._bot._do("change", null, { room: this, question, title, ...more });
  }

  close(question, more = {}) {
    return this._bot._do("close", null, { room: this, question, ...more });
  }

  saveFile(file, to) {
    return this._bot._do("save_file", "path", { room: this, file, to });
  }

  joinVoice(side = "") {
    return this._bot._do("join_voice", null, { room: this, side });
  }
}

class Actions {
  chatWith(person) {
    return this._do("chat_with", "room", { person });
  }

  leaveVoice() {
    return this._do("leave_voice", null, {});
  }

  decline(person) {
    return this._do("decline", null, { person });
  }

  play(pcm) {
    return this._do("play", null, { pcm });
  }

  stopPlaying() {
    return this._do("stop_playing", null, {});
  }

  listen(on = true) {
    return this._do("listen", null, { on });
  }

  watch(person, on = true) {
    return this._do("watch", null, { person, on });
  }

  status(text) {
    return this._do("status", null, { text });
  }

  log(text) {
    return this._do("log", null, { text });
  }
}

// ---- end of the generated part

class Room extends RoomActions {}

/** A message or a command, which can be replied to. */
class Answerable {
  reply(text, more = {}) {
    return this.room.say(text, { ...more, reply_to: this.id });
  }

  react(emoji, on = true) {
    return this.room.react(this.id, emoji, on);
  }
}

/** An object in a file. */
class Kept {
  constructor(bot, name) {
    if (!bot.folder) throw new WarbleError("data can be used once the bot runs");
    this.path = path.join(bot.folder, name);
    this.old = fs.existsSync(this.path) ? fs.readFileSync(this.path, "utf8") : "{}";
    this.data = JSON.parse(this.old);
    bot._kept.push(this);
  }

  save() {
    const now = JSON.stringify(this.data, null, 1);
    if (now === this.old) return;
    fs.mkdirSync(path.dirname(this.path), { recursive: true });
    // The old file stays whole if this goes wrong halfway.
    fs.writeFileSync(`${this.path}.part`, now);
    fs.renameSync(`${this.path}.part`, this.path);
    this.old = now;
  }
}

class Bot extends Actions {
  me;
  owner;
  test = false;
  rooms = new Map();
  folder;
  _kept = [];
  #data;
  #commands = new Map();
  #events = new Map();
  #suggests = new Map();
  #waits = new Map();
  #n = 0;
  #runs = false;
  #failed = false;
  #out = process.stdout.write.bind(process.stdout);

  get data() {
    this.#data ??= new Kept(this, "bot.json");
    return this.#data.data;
  }

  command(name, about, params, f) {
    this.#commands.set(name, [{ name, about, params }, f]);
  }

  suggest(command, param, f) {
    this.#suggests.set(`${command}\n${param}`, f);
  }

  on(name, f) {
    this.#events.set(name, [...(this.#events.get(name) ?? []), f]);
  }

  every(seconds, f) {
    setInterval(() => this.#call(f), seconds * 1000).unref();
  }

  run() {
    if (process.stdin.isTTY) {
      console.error("Warble has to start this. Turn the bot on in Warble, or try it with: warble bot test");
      process.exit(1);
    }
    // What the bot prints goes to its log.
    console.log = console.info = console.debug = console.error;
    process.on("unhandledRejection", (e) => {
      console.error(e);
      this.#failed = true;
    });
    this.#runs = true;
    const commands = [...this.#commands.values()].map(([c]) => ({
      ...c,
      params: c.params.map((p) => ({ ...p, suggests: p.suggests || this.#suggests.has(`${c.name}\n${p.name}`) })),
    }));
    this.#write({ type: "ready", commands });
    const lines = readline.createInterface({ input: process.stdin });
    lines.on("line", (l) => this.#happens(JSON.parse(l)));
    lines.on("close", () => this.#end());
  }

  #end() {
    this.#save();
    // A test ends well only if everything in it did.
    process.exit(this.test && this.#failed ? 1 : 0);
  }

  async #happens(d) {
    const name = d.type;
    if (name === "done") {
      const [yes, no] = this.#waits.get(d.n) ?? [];
      this.#waits.delete(d.n);
      if (d.error) no?.(new WarbleError(d.error));
      else yes?.(d);
      return;
    }
    if (name === "hello") {
      this.folder = d.data;
      ({ me: this.me, owner: this.owner, test: this.test } = d);
    } else if (name === "room") {
      // The same room stays the same object, so the bot can hold on to it.
      const room = this.rooms.get(d.room.id) ?? new Room(this);
      this.rooms.set(d.room.id, Object.assign(room, d.room));
      d.room = d.room.id;
    }
    const e = this.#read(name, d, name === "message" || name === "command" ? new Answerable() : {});
    delete e.type;
    if (name === "room_gone") this.rooms.delete(e.room.id);
    const all = (this.#events.get(name) ?? []).map((f) => this.#call(() => f(e), name !== "sound" && name !== "video"));
    if (name === "command" && this.#commands.has(e.name)) {
      if (!(await this.#call(() => this.#commands.get(e.name)[1](e)))) {
        await this.#call(() => e.reply("That didn't work. The bot's owner can see why in its log."));
      }
    } else if (name === "typing") {
      let options = [];
      await this.#call(async () => (options = (await this.#suggests.get(`${e.command}\n${e.param}`)?.(e)) ?? []));
      this.#write({ type: "suggest", id: e.id, options: options.map(String) });
    } else if (name === "stop") {
      await Promise.all(all);
      this.#end();
    }
  }

  /** Puts rooms and bytes where Warble wrote an id or Base64. */
  #read(shape, d, into) {
    for (const [k, v] of Object.entries(d)) {
      const kind = SHAPES[shape]?.[k];
      const one = (v) => {
        if (kind === "room" || (kind === "Room" && typeof v === "string")) return this.#room(v);
        if (kind === "bytes") return new Uint8Array(Buffer.from(v, "base64"));
        return kind ? this.#read(kind, v, {}) : v;
      };
      into[k] = Array.isArray(v) ? v.map(one) : one(v);
    }
    return into;
  }

  #room(id) {
    return this.rooms.get(id) ?? Object.assign(new Room(this), { id, name: "", direct: false, people: [], voice: [] });
  }

  /** Calls a function of the bot. What goes wrong in it goes to the log. */
  async #call(f, save = true) {
    try {
      await f();
      if (save) this.#save();
      return true;
    } catch (e) {
      console.error(e);
      this.#failed = true;
      return false;
    }
  }

  #save() {
    this._kept.forEach((k) => k.save());
  }

  #write(d) {
    this.#out(`${JSON.stringify(plain(d))}\n`);
  }

  /** Has Warble do something, and waits until it has. */
  async _do(action, gives, values) {
    if (!this.#runs) throw new WarbleError("the bot doesn't run yet");
    const n = ++this.#n;
    const d = await new Promise((yes, no) => {
      this.#waits.set(n, [yes, no]);
      this.#write({ type: action, n, ...values });
    });
    if (gives === "room") return this.#room(d.id);
    return gives ? d[gives] : undefined;
  }
}

/** What goes to Warble: ids instead of rooms, people and messages. */
function plain(v, inside = false) {
  if (v instanceof Uint8Array) return Buffer.from(v.buffer, v.byteOffset, v.byteLength).toString("base64");
  if (Array.isArray(v)) return v.map((x) => plain(x, true));
  if (v === null || typeof v !== "object") return v;
  if (inside && typeof v.id === "string") return v.id;
  return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, plain(x, true)]));
}

module.exports = { Bot, WarbleError, VERSION };
