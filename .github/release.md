This is the first public beta of Warble. Make a room, send your friends the invite and talk, with nothing to host and no account to make.

Expect a few rough edges. If something breaks, please [report it](https://github.com/pjs/warble/issues/new/choose).

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/pjs/warble/v{version}/.github/pictures/room-dark.webp">
  <img alt="A Warble room with friends in voice, the chat open and a game being streamed" src="https://raw.githubusercontent.com/pjs/warble/v{version}/.github/pictures/room.webp">
</picture>

### What you can do in this beta

- Talk in a room, or split off into a side room when a few of you need your own voice channel.
- Share a game, a window or your whole screen, with its sound.
- Pop a stream out and keep it over your game.
- Send text, pictures and files, and search everything you have.
- Message or call one friend directly.
- Link a second PC, and save a recovery code in case you lose one.

### Which file to download

| Your system | File |
| --- | --- |
| Windows 11, version 25H2 or later | [Warble-{version}-windows-x64-setup.exe](https://github.com/pjs/warble/releases/download/v{version}/Warble-{version}-windows-x64-setup.exe) |
| The same on ARM, such as a PC with a Snapdragon chip | [Warble-{version}-windows-arm64-setup.exe](https://github.com/pjs/warble/releases/download/v{version}/Warble-{version}-windows-arm64-setup.exe) |
| macOS 26 or later, on a Mac with Apple silicon (M1 or newer) | [Warble-{version}-macos-arm64.dmg](https://github.com/pjs/warble/releases/download/v{version}/Warble-{version}-macos-arm64.dmg) |
| Most Linux systems, on an Intel or AMD processor | [Warble-linux-x86_64.AppImage](https://github.com/pjs/warble/releases/download/v{version}/Warble-linux-x86_64.AppImage) |
| Ubuntu and Debian, on an Intel or AMD processor | [warble_{version}_amd64.deb](https://github.com/pjs/warble/releases/download/v{version}/warble_{version}_amd64.deb) |

- **Windows and macOS** warn you the first time, because these files aren’t signed by Microsoft or Apple. [Here is what to do.](https://github.com/pjs/warble#faq)
- **On a Mac,** drag Warble into Applications before you open it. It can’t update itself anywhere else. If you replace an older version this way, macOS asks once for your Mac’s password, so that Warble can open its data. Choose **Always Allow**.
- **On Linux,** an AppImage only opens once it is allowed to run: right-click it, choose **Properties** and turn on **Executable as Program**.

The other files are for Warble itself, which updates with them, and for [bots](https://pjs.github.io/warble/bots/) on a computer without a screen.

### Check your download

Every file was built on GitHub from this tag. You can confirm that yourself:

```
gh attestation verify Warble-{version}-windows-x64-setup.exe --repo pjs/warble --signer-workflow pjs/warble/.github/workflows/release.yml --source-ref refs/heads/main
```

Everything that changed: [commits/v{version}](https://github.com/pjs/warble/commits/v{version})
