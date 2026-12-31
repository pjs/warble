# Writing a bot for Warble

This page is for whoever writes the bot, a person or an AI coding tool. Warble puts a copy of it into every new bot.

A bot is an ordinary program in a folder of its own. Warble starts it, stops it, and talks to it over its standard
input and output. It handles the bot's key, the encryption and all connections, so the program only deals with rooms,
people and messages. One bot can be in many rooms at once. Its program runs once for all of them.

## The folder

| File | What it is |
| --- | --- |
| `bot.toml` | Makes the folder a bot. |
| `bot.py`, `bot.js` or `src/main.rs` | The program. |
| `warble.py`, `warble.js` with `warble.d.ts`, or `warble-bot/` | The helper library. Leave it as it is. |
| `data/` | What the bot remembers. It is made when the bot runs, and doesn't belong in a repository. |

`bot.toml` has these lines:

```toml
name = "Dice"
description = "Rolls dice"      # A few words for the bot's profile.
icon = "dices"                  # A name from the list at the end, or a picture in this folder (PNG, JPEG or GIF).
run = "python bot.py"           # The command that starts the bot, run in this folder.
hears_bots = false              # Set it to true if the bot should also hear what other bots say. Two bots that answer
                                # each other never stop, so answer only what is meant for this one.
```

`python` finds a virtual environment in `.venv` by itself. For a program with spaces in its name, `run` can be a list:
`run = ["my program", "--fast"]`. Commands aren't listed here. They come from the code.

## Trying it

```
warble bot check                      Looks for mistakes in bot.toml and starts the program once.
warble bot test "/roll 2d6" "hello"   Runs the bot in a pretend room and shows what it answers.
warble bot logs                       Shows the end of the bot's log.
warble bot restart                    Starts the bot again.
warble bot new "Dice" --rust          Makes a new bot, in Python unless told otherwise (--javascript, --rust).
```

`check` and `test` end with exit code 1 if something went wrong, also in one of the bot's own functions.

They work on the folder they are run in, or on the one given with `--in`.

If `warble` isn't found, use the full path of the program.

`test` needs no network and bothers nobody. It starts the bot with an empty `data` folder that is thrown away afterwards.
Each step is one argument, or one line of standard input:

| Step | What happens |
| --- | --- |
| `/roll 2d6` | Alice uses a command. With one field, everything after the name is its value. |
| `/play Song=Harbor Lights, Volume=40` | A command with several fields. Fields that are left out keep their default. |
| `hello` | Alice writes a message. `@Dice hello` mentions the bot. |
| `Bob: hello` | Bob does, or anything else in this list. People who aren't there yet come in. |
| `!press Chess` | Alice presses a button of the bot's last question. |
| `!fill Name=Harbor, Size=4` | Alice fills in the fields of the bot's last question. |
| `!react 👍` | Alice reacts to the bot's last message. |
| `!type /play Song=har` | Alice types in a field, for suggestions. |
| `!join`, `!leave` | Alice joins voice, or leaves it. |
| `!wait 5` | Nothing happens for five seconds. |

The exit code is 0 if the program didn't crash and nothing it asked for went wrong.

**Only the owner of a bot turns it on and picks its rooms**, in Warble under Settings, Bots. No file or command does that.
Ask them to do it once the bot works in `test`. A bot that is on starts again by itself whenever a file in its folder is
saved.

## The code

The three libraries have the same parts under the same names. Python and Rust do one thing at a time, so whatever takes
longer than a moment has to go to the background there. In JavaScript, every action is a promise.

**Python**, 3.9 or later:

```python
from warble import Bot, Param

bot = Bot()

@bot.command("music play", "Plays a song", [
    Param("Song", suggests=True),
    Param("Volume", "number", min=0, max=100, default=60),
])
def play(c):                                        # A CommandEvent.
    c.reply(f"{c.by.name} wants {c.values['Song']} at {c.values['Volume']}")

@bot.suggest("music play", "Song")
def songs(t):                                       # A TypingEvent.
    return [s for s in SONGS if t.text.lower() in s.lower()]

@bot.on("message")                                  # Any event from the list below.
def message(m):
    if m.mentioned:
        id = m.room.say("Which one?", reply_to=m)   # Actions give back what the list says, and raise warble.Error.
        m.room.data["asked"] = id                   # Still there after a restart. Each room has its own.

@bot.every(60)                                      # Seconds.
def tick():
    for room in bot.rooms.values(): ...

bot.background(function, argument)                  # For whatever takes long.
bot.run()                                           # Always the last line.
```

**JavaScript**, Node.js 18 or later. `warble.d.ts` has the types:

```js
const { Bot } = require("./warble.js");             // Or: import { Bot } from "./warble.js";

const bot = new Bot();
const song = { name: "Song", suggests: true };
const volume = { name: "Volume", kind: "number", min: 0, max: 100, default: 60 };

bot.command("music play", "Plays a song", [song, volume], (c) => c.reply(`Playing ${c.values.Song}`));
bot.suggest("music play", "Song", (t) => SONGS.filter((s) => s.includes(t.text)));
bot.on("message", async (m) => {
  const id = await m.room.say("Which one?", { reply_to: m });
  m.room.data.asked = id;
});
bot.every(60, () => {});
bot.run();
```

The actions are written the JavaScript way: `save_file` is `room.saveFile`, `join_voice` is `room.joinVoice`.

**Rust**:

```rust
use warble_bot::{Ask, Bot, Event, Param};

fn main() {
    let mut bot = Bot::new();
    let fields = vec![Param::text("Song"), Param::number("Volume", 0, 100).or(60)];
    bot.command("music play", "Plays a song", fields, |bot, c| {
        bot.reply(c, format!("Playing {} at {:?}", c.text("Song"), c.number("Volume")))?;
        Ok(())
    });
    bot.on(|bot, event| {
        if let Event::Message(m) = event && m.mentioned {
            let id = bot.ask(Ask { room: m.room.clone(), title: "Which one?".into(), ..Ask::default() })?;
            bot.keep(&m.room, &id)?;                    // Read it again with bot.kept(&m.room)?
        }
        Ok(())
    });
    bot.run();
}
```

Every action is a struct of the same name for `bot.act(…)`. `bot` can be cloned and moved to other threads.

## Good to know

- `print`, `console.log` and `println!` write to the bot's log. So does everything that goes wrong in a function of the
  bot, which doesn't stop it.
- Text can have `**bold**`, `*italic*`, `` `code` ``, code blocks, `> quotes` and links. `@Name` mentions someone.
  Everything after 4,000 characters goes along as a file.
- A room shows at most ten messages in ten seconds from everyone who writes, and from a bot as well. What comes faster
  isn't lost but shows later, so put what belongs together into one message and edit it when something changes. When a
  hundred of a bot's messages wait, `say` fails until some of them show.
- What people fill in has been checked already: numbers are within their limits and nothing that is needed is missing. A
  field without a default that is optional can be empty: `None`, `null`, or missing.
- A time is the number of milliseconds since 1970, in UTC.
- `late` is true for a message that was written while the bot was off. A bot usually leaves those alone. Commands that
  waited for more than three minutes never arrive.
- Someone who can write to the bot isn't necessarily its owner. Compare `by.id` with `bot.owner.id` before doing
  anything that only the owner should be able to do.
- In voice, `play` takes raw sound and comes back when less than half a second of it is left, so a loop over pieces of
  any length plays without gaps. ffmpeg turns any file into the right kind:
  `ffmpeg -i song.mp3 -f s16le -ar 48000 -ac 2 -`
- The bot is in one call at a time. `listen` gives each person's voice separately, 10 ms at a time.
- Rooms refuse some things from a bot: removing people, changing roles or settings, and making invites.
- Whoever changes a bot's messages for people should keep them short, and speak plainly.

## Everything a bot hears and does

<!-- generated -->

### Events

Functions for `bot.on` get one of these.

**`hello`** The first thing a program hears.

| Name | Kind | What it is |
| --- | --- | --- |
| `version` | number | The version of this list of messages. |
| `me` | Person | The bot itself. |
| `owner` | Person | Whose bot it is. |
| `data` | text | The folder for whatever the bot wants to keep. |
| `test` | yes or no | It runs in a pretend room, for a test. |

**`room`** How a room is now. It comes for every room at the start, and again whenever something about it changes.

| Name | Kind | What it is |
| --- | --- | --- |
| `room` | Room | The room. |

**`room_gone`** The bot isn't in this room any more.

| Name | Kind | What it is |
| --- | --- | --- |
| `room` | room | The room. |

**`message`** Someone wrote something.

| Name | Kind | What it is |
| --- | --- | --- |
| `room` | room | Where. |
| `id` | text | For replies, reactions and the like. |
| `by` | Person | Who wrote it. |
| `text` | text | What they wrote. |
| `reply_to` | text, or nothing | The message it answers. |
| `files` | list of File | What came with it. |
| `mentioned` | yes or no | It mentions the bot, answers it, or is in a chat with only the bot. |
| `late` | yes or no | It was written a while ago, while the bot was away. |
| `at` | time | When it was written. |

**`edited`** Someone changed a message of theirs.

| Name | Kind | What it is |
| --- | --- | --- |
| `room` | room | Where. |
| `id` | text | The message. |
| `by` | Person | Who wrote it. |
| `text` | text | What it says now. |

**`deleted`** Messages were deleted.

| Name | Kind | What it is |
| --- | --- | --- |
| `room` | room | Where. |
| `ids` | list of text | The messages. |

**`reaction`** Someone reacted to a message, or took it back.

| Name | Kind | What it is |
| --- | --- | --- |
| `room` | room | Where. |
| `message` | text | To what. |
| `by` | Person | Who. |
| `emoji` | text | With what. |
| `on` | yes or no | They took it back if this is false. |

**`command`** Someone used one of the bot's commands. Warble has checked the values already.

| Name | Kind | What it is |
| --- | --- | --- |
| `room` | room | Where. |
| `id` | text | The message with the command, for a reply. |
| `by` | Person | Who used it. |
| `name` | text | Which one. |
| `values` | values by name | What they filled in. A person is a `Person`, a file is a `File`, and a time is a number. |

**`answer`** Someone answered a question of the bot, changed their answer, or took it back.

| Name | Kind | What it is |
| --- | --- | --- |
| `room` | room | Where. |
| `question` | text | Which one. |
| `by` | Person | Who. |
| `button` | number, or nothing | The button they pressed, counted from 0, or nothing if they pressed none. |
| `values` | values by name | What they filled in. |
| `on` | yes or no | They took their answer back if this is false. |

**`typing`** Someone fills in a field that suggests something. Answer with `suggest`.

| Name | Kind | What it is |
| --- | --- | --- |
| `id` | number | To be repeated in the answer. |
| `room` | room | Where. |
| `by` | Person | Who. |
| `command` | text | For which command. |
| `param` | text | In which field. |
| `text` | text | What it says so far. |

**`joined`** Someone else came into a room.

| Name | Kind | What it is |
| --- | --- | --- |
| `room` | room | Which one. |
| `person` | Person | Who. |

**`left`** Someone left a room, or was removed.

| Name | Kind | What it is |
| --- | --- | --- |
| `room` | room | Which one. |
| `person` | Person | Who. |

**`voice_joined`** Someone else joined voice.

| Name | Kind | What it is |
| --- | --- | --- |
| `room` | room | Where. |
| `side` | text | In which side room, or nothing for the room itself. |
| `person` | Person | Who. |

**`voice_left`** Someone else left voice.

| Name | Kind | What it is |
| --- | --- | --- |
| `room` | room | Where. |
| `side` | text | In which side room, or nothing for the room itself. |
| `person` | Person | Who. |

**`stream_started`** Someone shows something.

| Name | Kind | What it is |
| --- | --- | --- |
| `room` | room | Where. |
| `stream` | Stream | What. |

**`stream_ended`** Someone stopped showing something.

| Name | Kind | What it is |
| --- | --- | --- |
| `room` | room | Where. |
| `person` | Person | Who. |

**`call`** Someone calls the bot back after it called them. Pick up by joining voice in their chat, or `decline`.

| Name | Kind | What it is |
| --- | --- | --- |
| `room` | room | The chat with them. |
| `by` | Person | Who. |

**`sound`** 10 ms of what one person says, or of what they show. It comes only after `listen`, and only while there is something to hear.

| Name | Kind | What it is |
| --- | --- | --- |
| `person` | Person | Whose it is. |
| `stream` | yes or no | It is the sound of their stream, not their voice. |
| `at` | time | When it was heard. |
| `pcm` | bytes | 48,000 samples a second, two channels, 16 bits, little-endian. |

**`video`** One picture of a stream the bot watches, as it was encoded.

| Name | Kind | What it is |
| --- | --- | --- |
| `person` | Person | Whose stream it is. |
| `at` | time | Milliseconds since the stream began. |
| `key` | yes or no | It needs none of the pictures before it. |
| `codec` | text | `h264`. |
| `width` | number | In pixels. |
| `height` | number | In pixels. |
| `data` | bytes | The encoded picture. |

**`voice_ended`** The bot isn't in voice any more.

**`stop`** The bot was turned off. The program has a few seconds to end.

### Actions

Those with a `room` belong to a room, as in `room.say`. The others belong to `bot`.

**`say`** Writes a message. Gives its id.

| Name | Kind | What it is |
| --- | --- | --- |
| `room` | room | Where. |
| `text` | text | What. |
| `reply_to` | text, or nothing | The message it answers. |
| `files` | list of text | The paths of files to send with it. |

**`edit`** Changes a message of the bot.

| Name | Kind | What it is |
| --- | --- | --- |
| `room` | room | Where. |
| `message` | text | Which one. |
| `text` | text | What it says from now on. |

**`delete`** Deletes a message of the bot.

| Name | Kind | What it is |
| --- | --- | --- |
| `room` | room | Where. |
| `message` | text | Which one. |

**`react`** Reacts to a message, or takes it back.

| Name | Kind | What it is |
| --- | --- | --- |
| `room` | room | Where. |
| `message` | text | Which one. |
| `emoji` | text | With what. |
| `on` | yes or no, `yes` by default | False takes it back. |

**`ask`** Posts a question that people answer with buttons or fields. With both, each answer holds the button and the fields as they are by then. Gives its id.

| Name | Kind | What it is |
| --- | --- | --- |
| `room` | room | Where. |
| `title` | text | The question. |
| `text` | text | More about it. |
| `to` | list of text | The people who see it, or nobody for everyone. |
| `picture` | text, or nothing | The path of a picture to show above it. |
| `buttons` | list of text | What to choose from. |
| `fields` | list of Param | What to fill in. |
| `open` | yes or no | Everyone sees who answered what. Otherwise, only the bot does. |
| `voice` | yes or no | Adds a button to join voice. |
| `watch` | text, or nothing | Adds a button to watch this person's stream. |

**`change`** Replaces a question. The answers stay.

| Name | Kind | What it is |
| --- | --- | --- |
| `room` | room | Where. |
| `question` | text | Which one. |
| `title` | text | The question. |
| `text` | text | More about it. |
| `buttons` | list of text | What to choose from. |
| `fields` | list of Param | What to fill in. |
| `open` | yes or no | Everyone sees who answered what. |
| `voice` | yes or no | Has a button to join voice. |
| `watch` | text, or nothing | Has a button to watch this person's stream. |

**`close`** Takes no more answers to a question.

| Name | Kind | What it is |
| --- | --- | --- |
| `room` | room | Where. |
| `question` | text | Which one. |
| `why` | text | What it says below, such as `Closed` or `Friday it is`. |
| `winner` | number, or nothing | The button that won, counted from 0. |

**`save_file`** Saves a file from a message, and fetches it first if it isn't here yet. Gives the path.

| Name | Kind | What it is |
| --- | --- | --- |
| `room` | room | Where the message is. |
| `file` | text | Which file. |
| `to` | text, or nothing | The path to save it at. Otherwise it goes to the folder for the bot's data. |

**`chat_with`** Opens the chat with someone the bot shares a room with. Gives the room.

| Name | Kind | What it is |
| --- | --- | --- |
| `person` | text | Who. |

**`join_voice`** Joins voice, and leaves where the bot was before.

| Name | Kind | What it is |
| --- | --- | --- |
| `room` | room | Where. |
| `side` | text | A side room, which is made if there is none with this name, or nothing for the room itself. |

**`leave_voice`** Leaves voice.

**`decline`** Doesn't pick up when someone calls.

| Name | Kind | What it is |
| --- | --- | --- |
| `person` | text | Who. |

**`play`** Plays sound in voice, after what is still to be played.

| Name | Kind | What it is |
| --- | --- | --- |
| `pcm` | bytes | 48,000 samples a second, two channels, 16 bits, little-endian. |

**`stop_playing`** Drops what is still to be played.

**`listen`** Starts or stops the `sound` events while the bot is in voice.

| Name | Kind | What it is |
| --- | --- | --- |
| `on` | yes or no, `yes` by default | Whether to hear. |

**`watch`** Starts or stops the `video` events of someone's stream.

| Name | Kind | What it is |
| --- | --- | --- |
| `person` | text | Whose. |
| `on` | yes or no, `yes` by default | Whether to watch. |

**`status`** Sets the note on the bot's card.

| Name | Kind | What it is |
| --- | --- | --- |
| `text` | text | The note, or nothing. |

**`log`** Writes a line to the bot's log, which its owner can read.

| Name | Kind | What it is |
| --- | --- | --- |
| `text` | text | The line. |

### Types

What events and actions are made of.

**`Person`** A person or a bot.

| Name | Kind | What it is |
| --- | --- | --- |
| `id` | text | Stays the same, also when they change their name. |
| `name` | text | What they are called in this room. |
| `bot` | yes or no | They are a bot. |

**`File`** A file that came with a message.

| Name | Kind | What it is |
| --- | --- | --- |
| `id` | text | For `save_file`. |
| `name` | text | Its name, with the ending. |
| `size` | number | How many bytes it has. |
| `kind` | text | `picture`, `video`, `sound` or `other`. |

**`Stream`** Something that someone shows.

| Name | Kind | What it is |
| --- | --- | --- |
| `person` | Person | Who shows it. |
| `title` | text | What it is, such as the name of a game. |

**`Voice`** The voice of a room, or one of its side rooms.

| Name | Kind | What it is |
| --- | --- | --- |
| `side` | text | The name of the side room, or nothing for the room itself. |
| `people` | list of Person | Who is in it. |
| `streams` | list of Stream | What they show. |

**`Room`** A room the bot is in, or its chat with one person.

| Name | Kind | What it is |
| --- | --- | --- |
| `id` | text | Stays the same, also when the room gets a new name. |
| `name` | text | The room's name, or the person's. |
| `direct` | yes or no | It is a chat with one person. |
| `people` | list of Person | Everyone in it, the bot too. |
| `voice` | list of Voice | Who is in voice, with the room itself first. |

**`Param`** Something a command or a question asks for.

| Name | Kind | What it is |
| --- | --- | --- |
| `name` | text | What people see above the field, and the name of its value. |
| `kind` | text, `text` by default | `text`, `number`, `yes_no`, `choice`, `person`, `file` or `time`. |
| `hint` | text, or nothing | Shown in the field while it is empty. |
| `options` | list of text | What to choose from, or what to suggest for a text. |
| `min` | number, or nothing | The smallest number it takes. |
| `max` | number, or nothing | The largest number it takes. |
| `default` | any value, or nothing | What it is if nobody changes it. |
| `optional` | yes or no | It can stay empty. |
| `suggests` | yes or no | Warble asks the bot for suggestions while someone types. |

**`Command`** A command people can use.

| Name | Kind | What it is |
| --- | --- | --- |
| `name` | text | Without the slash. Related ones share their first word, as in `music play`. |
| `about` | text | What it does, in a few words. |
| `params` | list of Param | What it asks for. |

### Icons

`app-window`, `arrow-down`, `arrow-left`, `arrow-right`, `arrow-up`, `arrow-up-down`, `at-sign`, `audio-lines`, `ban`,
`bell`, `bell-off`, `bold`, `bot`, `calendar-check`, `camera`, `chart-column`, `check`, `chevron-down`, `chevron-left`,
`chevron-right`, `chevron-up`, `circle`, `circle-alert`, `circle-check`, `clock`, `code`, `copy`, `corner-down-left`,
`corner-down-right`, `crown`, `dices`, `download`, `ellipsis`, `eraser`, `external-link`, `eye`, `eye-off`, `file`,
`file-archive`, `file-text`, `fingerprint`, `flame`, `folder-open`, `gamepad-2`, `globe`, `grip`, `hammer`, `hand`,
`hard-drive`, `hash`, `headphone-off`, `headphones`, `history`, `house`, `image`, `image-plus`, `info`, `italic`,
`key-round`, `keyboard`, `laptop`, `layout-grid`, `link`, `lock`, `log-in`, `log-out`, `maximize`, `maximize-2`,
`message-circle`, `message-square`, `message-square-plus`, `mic`, `mic-off`, `minimize`, `minimize-2`, `minus`,
`monitor`, `monitor-off`, `monitor-play`, `monitor-up`, `monitor-x`, `moon`, `moon-star`, `mouse-pointer-click`,
`move-right`, `music`, `network`, `palette`, `panel-left`, `paperclip`, `pause`, `pencil`, `phone`, `phone-incoming`,
`phone-missed`, `phone-off`, `picture-in-picture-2`, `pin`, `play`, `plus`, `power`, `qr-code`, `quote`, `refresh-cw`,
`reply`, `scan-face`, `scroll-text`, `search`, `server`, `settings`, `shield`, `shield-alert`, `shield-check`, `signal`,
`sliders-horizontal`, `smartphone`, `smile`, `sparkles`, `square`, `square-code`, `strikethrough`, `sun`, `terminal`,
`text-cursor`, `trash-2`, `triangle-alert`, `type`, `undo-2`, `upload`, `user`, `user-minus`, `user-plus`, `user-x`,
`users`, `volume-1`, `volume-2`, `volume-x`, `waves`, `wifi`, `wifi-off`, `x`

<!-- end of the generated part -->
