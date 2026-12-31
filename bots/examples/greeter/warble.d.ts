// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

/** Something that Warble couldn't do for the bot, and why. */
export declare class WarbleError extends Error {}

/** What a room keeps for the bot. */
export interface RoomBase {
  /**
   * Whatever the bot wants to remember about this room, which is still there after a restart. It takes what JSON can
   * hold. No other room sees it.
   */
  data: Record<string, any>;
}

/** A message or a command, which can be replied to. */
export interface Answerable {
  /** Answers it with a message. Gives its id. */
  reply(text: string, more?: { files?: string[] }): Promise<string>;

  /** Reacts to it, or takes it back. */
  react(emoji: string, on?: boolean): Promise<void>;
}

// ---- generated
// This part is written by bots/generate.py. Change protocol.json instead.

/** What a bot can do in a room. */
export interface RoomActions extends RoomBase {
  /** Writes a message. Gives its id. */
  say(text: string, more?: { reply_to?: string | { id: string }; files?: string[] }): Promise<string>;

  /** Changes a message of the bot. */
  edit(message: string | { id: string }, text: string): Promise<void>;

  /** Deletes a message of the bot. */
  delete(message: string | { id: string }): Promise<void>;

  /** Reacts to a message, or takes it back. */
  react(message: string | { id: string }, emoji: string, on?: boolean): Promise<void>;

  /**
   * Posts a question that people answer with buttons or fields. With both, each answer holds the button and the
   * fields as they are by then. Gives its id.
   */
  ask(title: string, more?: {
    text?: string;
    to?: (string | Person)[];
    picture?: string;
    buttons?: string[];
    fields?: Param[];
    open?: boolean;
    voice?: boolean;
    watch?: string | Person;
  }): Promise<string>;

  /** Replaces a question. The answers stay. */
  change(question: string | { id: string }, title: string, more?: {
    text?: string;
    buttons?: string[];
    fields?: Param[];
    open?: boolean;
    voice?: boolean;
    watch?: string | Person;
  }): Promise<void>;

  /** Takes no more answers to a question. */
  close(question: string | { id: string }, more?: { why?: string; winner?: number }): Promise<void>;

  /** Saves a file from a message, and fetches it first if it isn't here yet. Gives the path. */
  saveFile(file: string | File, to?: string): Promise<string>;

  /** Joins voice, and leaves where the bot was before. */
  joinVoice(side?: string): Promise<void>;
}

/** A person or a bot. */
export interface Person {
  /** Stays the same, also when they change their name. */
  id: string;
  /** What they are called in this room. */
  name: string;
  /** They are a bot. */
  bot: boolean;
}

/** A file that came with a message. */
export interface File {
  /** For `save_file`. */
  id: string;
  /** Its name, with the ending. */
  name: string;
  /** How many bytes it has. */
  size: number;
  /** `picture`, `video`, `sound` or `other`. */
  kind: string;
}

/** Something that someone shows. */
export interface Stream {
  /** Who shows it. */
  person: Person;
  /** What it is, such as the name of a game. */
  title: string;
}

/** The voice of a room, or one of its side rooms. */
export interface Voice {
  /** The name of the side room, or nothing for the room itself. */
  side: string;
  /** Who is in it. */
  people: Person[];
  /** What they show. */
  streams: Stream[];
}

/** A room the bot is in, or its chat with one person. */
export interface Room extends RoomActions {
  /** Stays the same, also when the room gets a new name. */
  id: string;
  /** The room's name, or the person's. */
  name: string;
  /** It is a chat with one person. */
  direct: boolean;
  /** Everyone in it, the bot too. */
  people: Person[];
  /** Who is in voice, with the room itself first. */
  voice: Voice[];
}

/** Something a command or a question asks for. */
export interface Param {
  /** What people see above the field, and the name of its value. */
  name: string;
  /** `text`, `number`, `yes_no`, `choice`, `person`, `file` or `time`. */
  kind?: string;
  /** Shown in the field while it is empty. */
  hint?: string;
  /** What to choose from, or what to suggest for a text. */
  options?: string[];
  /** The smallest number it takes. */
  min?: number;
  /** The largest number it takes. */
  max?: number;
  /** What it is if nobody changes it. */
  default?: unknown;
  /** It can stay empty. */
  optional?: boolean;
  /** Warble asks the bot for suggestions while someone types. */
  suggests?: boolean;
}

/** A command people can use. */
export interface Command {
  /** Without the slash. Related ones share their first word, as in `music play`. */
  name: string;
  /** What it does, in a few words. */
  about?: string;
  /** What it asks for. */
  params?: Param[];
}

/** The first thing a program hears. */
export interface HelloEvent {
  /** The version of this list of messages. */
  version: number;
  /** The bot itself. */
  me: Person;
  /** Whose bot it is. */
  owner: Person;
  /** The folder for whatever the bot wants to keep. */
  data: string;
  /** It runs in a pretend room, for a test. */
  test: boolean;
}

/** How a room is now. It comes for every room at the start, and again whenever something about it changes. */
export interface RoomEvent {
  /** The room. */
  room: Room;
}

/** The bot isn't in this room any more. */
export interface RoomGoneEvent {
  /** The room. */
  room: Room;
}

/** Someone wrote something. */
export interface MessageEvent extends Answerable {
  /** Where. */
  room: Room;
  /** For replies, reactions and the like. */
  id: string;
  /** Who wrote it. */
  by: Person;
  /** What they wrote. */
  text: string;
  /** The message it answers. */
  reply_to?: string;
  /** What came with it. */
  files: File[];
  /** It mentions the bot, answers it, or is in a chat with only the bot. */
  mentioned: boolean;
  /** It was written a while ago, while the bot was away. */
  late: boolean;
  /** When it was written. */
  at: number;
}

/** Someone changed a message of theirs. */
export interface EditedEvent {
  /** Where. */
  room: Room;
  /** The message. */
  id: string;
  /** Who wrote it. */
  by: Person;
  /** What it says now. */
  text: string;
}

/** Messages were deleted. */
export interface DeletedEvent {
  /** Where. */
  room: Room;
  /** The messages. */
  ids: string[];
}

/** Someone reacted to a message, or took it back. */
export interface ReactionEvent {
  /** Where. */
  room: Room;
  /** To what. */
  message: string;
  /** Who. */
  by: Person;
  /** With what. */
  emoji: string;
  /** They took it back if this is false. */
  on: boolean;
}

/** Someone used one of the bot's commands. Warble has checked the values already. */
export interface CommandEvent extends Answerable {
  /** Where. */
  room: Room;
  /** The message with the command, for a reply. */
  id: string;
  /** Who used it. */
  by: Person;
  /** Which one. */
  name: string;
  /** What they filled in. A person is a `Person`, a file is a `File`, and a time is a number. */
  values: Record<string, any>;
}

/** Someone answered a question of the bot, changed their answer, or took it back. */
export interface AnswerEvent {
  /** Where. */
  room: Room;
  /** Which one. */
  question: string;
  /** Who. */
  by: Person;
  /** The button they pressed, counted from 0, or nothing if they pressed none. */
  button?: number;
  /** What they filled in. */
  values: Record<string, any>;
  /** They took their answer back if this is false. */
  on: boolean;
}

/** Someone fills in a field that suggests something. Answer with `suggest`. */
export interface TypingEvent {
  /** To be repeated in the answer. */
  id: number;
  /** Where. */
  room: Room;
  /** Who. */
  by: Person;
  /** For which command. */
  command: string;
  /** In which field. */
  param: string;
  /** What it says so far. */
  text: string;
}

/** Someone else came into a room. */
export interface JoinedEvent {
  /** Which one. */
  room: Room;
  /** Who. */
  person: Person;
}

/** Someone left a room, or was removed. */
export interface LeftEvent {
  /** Which one. */
  room: Room;
  /** Who. */
  person: Person;
}

/** Someone else joined voice. */
export interface VoiceJoinedEvent {
  /** Where. */
  room: Room;
  /** In which side room, or nothing for the room itself. */
  side: string;
  /** Who. */
  person: Person;
}

/** Someone else left voice. */
export interface VoiceLeftEvent {
  /** Where. */
  room: Room;
  /** In which side room, or nothing for the room itself. */
  side: string;
  /** Who. */
  person: Person;
}

/** Someone shows something. */
export interface StreamStartedEvent {
  /** Where. */
  room: Room;
  /** What. */
  stream: Stream;
}

/** Someone stopped showing something. */
export interface StreamEndedEvent {
  /** Where. */
  room: Room;
  /** Who. */
  person: Person;
}

/** Someone calls the bot back after it called them. Pick up by joining voice in their chat, or `decline`. */
export interface CallEvent {
  /** The chat with them. */
  room: Room;
  /** Who. */
  by: Person;
}

/**
 * 10 ms of what one person says, or of what they show. It comes only after `listen`, and only while there is
 * something to hear.
 */
export interface SoundEvent {
  /** Whose it is. */
  person: Person;
  /** It is the sound of their stream, not their voice. */
  stream: boolean;
  /** When it was heard. */
  at: number;
  /** 48,000 samples a second, two channels, 16 bits, little-endian. */
  pcm: Uint8Array;
}

/** One picture of a stream the bot watches, as it was encoded. */
export interface VideoEvent {
  /** Whose stream it is. */
  person: Person;
  /** Milliseconds since the stream began. */
  at: number;
  /** It needs none of the pictures before it. */
  key: boolean;
  /** `h264`. */
  codec: string;
  /** In pixels. */
  width: number;
  /** In pixels. */
  height: number;
  /** The encoded picture. */
  data: Uint8Array;
}

/** The bot isn't in voice any more. */
export interface VoiceEndedEvent {
}

/** What came of an action that had a number, `n`, in it. */
export interface DoneEvent {
  /** The number. */
  n: number;
  /** The new message, question or chat. */
  id?: string;
  /** Where the file is. */
  path?: string;
  /** Why it didn't work. */
  error?: string;
}

/** The bot was turned off. The program has a few seconds to end. */
export interface StopEvent {
}

/** The events by the name that `bot.on` takes. */
export interface Events {
  hello: HelloEvent;
  room: RoomEvent;
  room_gone: RoomGoneEvent;
  message: MessageEvent;
  edited: EditedEvent;
  deleted: DeletedEvent;
  reaction: ReactionEvent;
  command: CommandEvent;
  answer: AnswerEvent;
  typing: TypingEvent;
  joined: JoinedEvent;
  left: LeftEvent;
  voice_joined: VoiceJoinedEvent;
  voice_left: VoiceLeftEvent;
  stream_started: StreamStartedEvent;
  stream_ended: StreamEndedEvent;
  call: CallEvent;
  sound: SoundEvent;
  video: VideoEvent;
  voice_ended: VoiceEndedEvent;
  done: DoneEvent;
  stop: StopEvent;
}

/** What a bot can do anywhere. */
export declare class Actions {
  /** Opens the chat with someone the bot shares a room with. Gives the room. */
  chatWith(person: string | Person): Promise<Room>;

  /** Leaves voice. */
  leaveVoice(): Promise<void>;

  /** Doesn't pick up when someone calls. */
  decline(person: string | Person): Promise<void>;

  /** Plays sound in voice, after what is still to be played. */
  play(pcm: Uint8Array): Promise<void>;

  /** Drops what is still to be played. */
  stopPlaying(): Promise<void>;

  /** Starts or stops the `sound` events while the bot is in voice. */
  listen(on?: boolean): Promise<void>;

  /** Starts or stops the `video` events of someone's stream. */
  watch(person: string | Person, on?: boolean): Promise<void>;

  /** Sets the note on the bot's card. */
  status(text: string): Promise<void>;

  /** Writes a line to the bot's log, which its owner can read. */
  log(text: string): Promise<void>;
}

// ---- end of the generated part

/** The bot. Give it commands and functions for events, then call `run`. */
export declare class Bot extends Actions {
  /** The bot itself. */
  me: Person;

  /** Whose bot it is. */
  owner: Person;

  /** It runs in a pretend room, for a test. */
  test: boolean;

  /** The rooms the bot is in and its chats with single people, by their ids. */
  rooms: Map<string, Room>;

  /** The folder for whatever else the bot wants to keep. */
  folder: string;

  /** Like `room.data`, for what belongs to no room. */
  data: Record<string, any>;

  /** Calls the function when someone uses the command. */
  command(name: string, about: string, params: Param[], f: (c: CommandEvent) => unknown): void;

  /** The function gives suggestions for a field while someone types in it. */
  suggest(command: string, param: string, f: (t: TypingEvent) => string[] | Promise<string[]>): void;

  /** Calls the function whenever something happens. */
  on<K extends keyof Events>(name: K, f: (e: Events[K]) => unknown): void;

  /** Calls the function over and over, with so many seconds in between. */
  every(seconds: number, f: () => unknown): void;

  /** Runs the bot until Warble stops it. */
  run(): void;
}

export declare const VERSION: number;
