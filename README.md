<p align="center">
  <picture>
  <source media="(prefers-color-scheme: dark)" srcset=".github/pictures/title-dark.svg">
  <img src=".github/pictures/title.svg" alt="Warble" width="176">
  </picture>
</p>

<h3 align="center">Peer-to-peer voice and text chat for groups, written in Rust.</h3>

<p align="center">Free and end-to-end encrypted, with no central server, account or ads.</p>

<p align="center">
  <a href="https://github.com/pjs/warble/actions/workflows/checks.yml"><img src="https://github.com/pjs/warble/actions/workflows/checks.yml/badge.svg?branch=main" alt="Build"></a>
  <a href="https://github.com/pjs/warble/releases/latest"><img src=".github/pictures/release.svg" alt="Latest release"></a>
  <a href="LICENSE"><img src=".github/pictures/license.svg" alt="License: GPL-3.0-or-later"></a>
</p>

<!-- GitHub underlines any space inside a link, so these stay on one line each. -->
<p align="center">
<a href="https://github.com/pjs/warble/releases/latest"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/pictures/windows-dark.svg"><img src=".github/pictures/windows.svg" alt="Download for Windows, 11 25H2 or later" width="216"></picture></a><!--
--><a href="https://github.com/pjs/warble/releases/latest"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/pictures/macos-dark.svg"><img src=".github/pictures/macos.svg" alt="Download for macOS, 26 or later, on an M1 or newer" width="216"></picture></a><!--
--><a href="https://github.com/pjs/warble/releases/latest"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/pictures/linux-dark.svg"><img src=".github/pictures/linux.svg" alt="Download for Linux on Intel or AMD, AppImage or .deb" width="216"></picture></a><br>
<small><a href="#faq">Why your PC may warn you the first time</a></small>
</p>

<p><picture>
<source media="(prefers-color-scheme: dark)" srcset=".github/pictures/room-dark.webp">
<img src=".github/pictures/room.webp" alt="A Warble room with friends in voice, the chat open and a friend’s game being streamed">
</picture></p>

## Getting started

<p><picture>
<source media="(max-width: 600px)" srcset=".github/pictures/steps-phone.svg">
<source media="(prefers-color-scheme: dark)" srcset=".github/pictures/steps-dark.svg">
<img src=".github/pictures/steps.svg" width="100%" alt="1. Make a room: install Warble, pick a name for yourself and create a room. 2. Send the link: drop the invite in any chat. It opens Warble, or shows where to get it. 3. Press Join: you’re in the room’s voice, with echo and background noise cleaned up.">
</picture></p>

## Features

<p>
<picture><source media="(prefers-reduced-motion: reduce) and (prefers-color-scheme:dark)" srcset=".github/pictures/voice-still-dark.webp"><source media="(prefers-reduced-motion: reduce)" srcset=".github/pictures/voice-still.webp"><source media="(prefers-color-scheme: dark)" srcset=".github/pictures/voice-dark.webp"><img src=".github/pictures/voice.webp" width="50%" alt="Friends in a room’s voice, with a ring around whoever is talking"></picture><!--
--><picture><source media="(prefers-color-scheme: dark)" srcset=".github/pictures/streams-dark.webp"><img src=".github/pictures/streams.webp" alt="Two friends sharing a game and a plan at the same time" width="50%"></picture>
<picture>
<source media="(max-width: 600px)" srcset=".github/pictures/talk-phone.svg">
<source media="(prefers-color-scheme: dark)" srcset=".github/pictures/talk-dark.svg">
<img src=".github/pictures/talk.svg" width="100%" alt="Voice chat: low-latency voice you can hop in and out of. Split off into a side room when a few of you queue up. Screen sharing: share a game or your whole screen, with sound, at 1080p and 60 fps or higher. Pop a friend’s out over your game.">
</picture>
</p>

<p>
<picture><source media="(prefers-color-scheme: dark)" srcset=".github/pictures/chat-dark.webp"><img src=".github/pictures/chat.webp" alt="A chat message with a map marked up for the group" width="50%"></picture><!--
--><picture><source media="(prefers-reduced-motion: reduce) and (prefers-color-scheme:dark)" srcset=".github/pictures/bots-still-dark.webp"><source media="(prefers-reduced-motion: reduce)" srcset=".github/pictures/bots-still.webp"><source media="(prefers-color-scheme: dark)" srcset=".github/pictures/bots-dark.webp"><img src=".github/pictures/bots.webp" width="50%" alt="A bot asking who is in for tonight, and a vote being added"></picture>
<picture>
<source media="(max-width: 600px)" srcset=".github/pictures/write-phone.svg">
<source media="(prefers-color-scheme: dark)" srcset=".github/pictures/write-dark.svg">
<img src=".github/pictures/write.svg" width="100%" alt="Text chat: pictures, files of any size, replies, reactions and search. It’s all still there next week. Bots: polls, dice rolls, music, or something only your group would want. They run on your own PC.">
</picture>
</p>

- **Direct messages and calls.** One-to-one, with the same encryption and screen sharing as a room.
- **Always on, if you want it.** [Run a bot in Docker](https://pjs.github.io/warble/bots/) on a NAS, Raspberry Pi or
  spare PC, and your room keeps going when everyone else is offline.
- **Post-quantum encryption.** Messages, calls and files are designed to stay private even against future quantum
  computers.
- **Native, not Electron.** Your graphics card draws the interface, with no web page underneath.
- **No telemetry.** It doesn’t track you or collect usage data, and there’s no setting that turns it on.

## Build a bot

Press **New bot** in Warble and you get a small working bot to change, in Python, JavaScript or Rust. Any other language
works too. Each new bot comes with [a guide](bots/AGENTS.md) that AI coding tools can read, so you can just ask for what
you want:

> Make a bot that asks who’s in for game night every Friday, and tells the room when four people say yes.

Try it in a pretend room with `warble bot test`, then turn it on and pick its rooms. To see how one is built, start from
an example: [polls](bots/examples/polls), [greeter](bots/examples/greeter) or [dice](bots/examples/dice-python).

A bot is a program with full access to the PC it runs on, so only run ones you trust.

## How it works

Most chat apps send everything through a company’s servers. Warble connects your PCs to each other instead, in one of
three ways:

<p><picture>
<source media="(max-width: 600px)" srcset=".github/pictures/ways-phone.svg">
<source media="(prefers-color-scheme: dark)" srcset=".github/pictures/ways-dark.svg">
<img src=".github/pictures/ways.svg" width="100%" alt="1. Straight to each other: what Warble tries first, at home or across the internet. 2. Through a friend: if two routers won’t connect, someone else in the room passes it along. 3. Through a relay: the last resort. A public relay carries it and can’t read any of it.">
</picture></p>

Friends find each other through people already in the room, then through a public address network called the Mainline DHT.
A room can turn public relays off.

## Privacy and security

> [!IMPORTANT]
> Warble is a hobby project and has had no independent security audit. Every release is reviewed for security with AI. If
> you find a problem, please [report it privately](https://github.com/pjs/warble/security/advisories/new).

Voice, chat, files and streams are end-to-end encrypted, so only the people in a room can read or hear what happens in
it. The [FAQ](#faq) explains how. Some things still show:

- People in a room with you, and anyone holding your invite link, can see your IP address.
- Address lookup, public relays and the update check see it too, but never what you say or send.
- A bot can read any room it’s added to, and so can whoever runs it.
- Friends keep what you sent them. Removing someone stops new messages, not old ones.

Pictures (JPEG, PNG, GIF, WebP, HEIC, AVIF, JPEG XL and TIFF) and videos (MP4, MOV, 3GP, MKV, WebM and AVI) go out without the place and time they were taken, or anything else the camera wrote into the file. What someone trimmed off an MP4, MOV or 3GP video is emptied, too, if it is in the usual formats (H.264, H.265 or AV1, with AAC). All other kinds, such as raw pictures, SVG, WMV, MTS, music and documents, can still contain all of that. Every file keeps its name.

The [privacy page](https://pjs.github.io/warble/privacy/) lists everything that leaves your PC.

## FAQ

<details>
<summary><b>Why does my PC warn me when I install it?</b></summary>

Warble isn’t signed by Microsoft or Apple, so your system checks with you the first time you open it.

- **Windows:** Edge may say that the file “isn’t commonly downloaded”. Choose **…** next to it, then **Keep**, and in the
  window that opens the small arrow beside **Delete** and **Keep anyway**. If a blue SmartScreen window comes when you
  open the file, choose **More info**, then **Run anyway**. Smart App Control blocks it completely on some PCs.
- **macOS:** drag Warble into Applications and open it once. macOS says that it wasn’t opened, so choose **Done**, not
  **Move to Trash**. Then go to **System Settings**, **Privacy & Security** and choose **Open Anyway**. Warble updates
  itself from then on. If you put a new version in place yourself instead, macOS asks once for your Mac’s password, so
  that Warble can open its data. Choose **Always Allow**.
- **Linux:** an AppImage only opens once it is allowed to run. Right-click it, choose **Properties** and turn on
  **Executable as Program**, or install the `.deb` instead. Warble needs an Intel or AMD processor, and Ubuntu 24.04,
  Debian 13, or another system from 2024 or later.

Each [release](https://github.com/pjs/warble/releases/latest) shows how to check that your download was built from this code.

</details>

<details>
<summary><b>Can I use Warble on two computers?</b></summary>

Yes. Choose **Link a device** in Settings, under **Devices**, and **I already use Warble** on the other computer. Your rooms
and messages come along.

Please don’t put Warble’s folder into Dropbox or another synced folder instead. When both computers have it open, each
replaces what the other has saved, and messages get lost.

</details>

<details>
<summary><b>What if Warble doesn’t start after an update?</b></summary>

Your PC may have been switched off right in the middle of it. Run the installer again. Your rooms and messages stay.

</details>

<details>
<summary><b>What happens when nobody else is online?</b></summary>

Your message waits on your PC and says so. It arrives when a friend comes online, or sooner through anyone in the room
who already has it. A bot on a spare PC can keep a room going around the clock.

</details>

<details>
<summary><b>How many people fit in a room?</b></summary>

100 members to start with, and the room’s owner can raise that. Voice has no fixed limit. In bigger calls, one friend’s
PC passes the sound along to everyone.

</details>

<details>
<summary><b>How do I remove Warble?</b></summary>

Uninstall it like any other app. An AppImage is only a file, so turn off **Start Warble when you sign in** in Settings
first, and then delete the file. Its line in the menu of your apps is `io.github.pjs.warble.desktop` in
`~/.local/share/applications`, and its icon is `warble.png` in `~/.local/share/icons/hicolor/256x256/apps`.

Your identity, messages and files stay on your PC in case you come back. To remove them too, delete this folder
afterwards. There is no other copy, so save your recovery code first if you want to keep your identity.

- **Windows:** `%LocalAppData%\Warble`
- **macOS:** `~/Library/Application Support/Warble`
- **Linux:** `~/.local/share/warble`

The nightly has a folder of its own beside that one, called `Warble Dev`, or `warble-dev` on Linux.

Two small things stay as well and do no harm. The key to that folder is an entry with `io.github.pjs.warble` in its name,
in Credential Manager on Windows, in Keychain Access on a Mac, and in your keyring on Linux. Without the folder it opens
nothing. If you let Warble through the Windows firewall, its rule is still in the list of allowed apps.

</details>

<details>
<summary><b>How does the encryption work?</b></summary>

Each room is an encrypted group, using a published standard called [MLS](https://www.rfc-editor.org/rfc/rfc9420.html). The
keys stay on the devices of the people in it.

- When someone joins or is removed, the room switches to new keys. A removed person can’t read anything sent after that.
- Every call has its own keys, so a friend or relay that only passes a call along can’t hear it.
- The keys use ML-KEM-1024 and ML-DSA-87, which are designed to hold up against future quantum computers.
- Everyone in a room sees the same 30-digit code. If yours matches your friends’, nobody is listening in the middle.

</details>

## Build from source

You need [Rust](https://rustup.rs). On Linux, also install the PipeWire and Wayland development packages, which on Ubuntu
and Debian is:

```sh
sudo apt install clang cmake nasm pkg-config libasound2-dev libdbus-1-dev \
  libpipewire-0.3-dev libudev-dev libwayland-dev
```

On Windows and macOS, install [CMake](https://cmake.org/download/) and [NASM](https://www.nasm.us) too, or on a Windows PC
with an ARM chip, CMake and [LLVM](https://releases.llvm.org). Then:

```sh
git clone https://github.com/pjs/warble
cd warble
cargo run --release
```

## Contributing

[Bug reports](https://github.com/pjs/warble/issues/new?template=bug.yml) and [ideas](https://github.com/pjs/warble/issues/new?template=idea.yml) are welcome from everyone,
and questions go in [Discussions](https://github.com/pjs/warble/discussions). Code changes are by invitation only, so start by sharing an idea.
Commits need a [sign-off](DCO.txt), which `git commit -s` adds.

## License

Warble is free software, licensed under the [GNU General Public License version 3 or later](LICENSE), with an [additional
permission](APP-STORE-EXCEPTION.md) that allows distribution through app stores. Contributions are accepted under the
same terms with a [DCO](DCO.txt) sign-off. Copyright © The Warble Contributors.
