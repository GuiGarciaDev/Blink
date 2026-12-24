# Blink (prototype)

Share your screen and game sound with up to three friends using a hotkey. Everything goes straight from
your PC to theirs, encrypted.

| Key | What it does |
|---|---|
| `Ctrl+F9` | Open the menu, then press a number (or Enter for the window you're using). `S` turns sound on or off. Press `Ctrl+F9` again to stop. |
| `Ctrl+F10` | Watch the friend who is live. If several are, choose with a number (or Enter for whoever started last). Press again to switch or close. |
| Mouse, wheel, `Up` / `Down`, `M` | Volume bar while watching: 0 to 200%, or mute. Remembered for each friend |
| `F11` or double-click | Full screen while watching |

If another app already uses a shortcut, Blink adds `Shift` or `Alt` to it. The window and tray menu show the one in use. To pick your own, open **Settings** in the window.

## Rooms
A room holds up to four people, including you. Everyone in it can share and watch.

1. You: click **Invite** and send or read out the code (like `K7QM-2XRD`).
   Make a new code for each friend.
2. Them: click **Join with a code** and type or paste it.

The tray icon's right-click menu can do all of this too.

Everyone needs a matching version of Blink (shown at the bottom of the window). Closing the window keeps Blink running:
look for the blue dot near the clock.

Each code works once and expires after 48 hours. After that everyone reconnects on their own. Only the person
who created the room can invite or remove people, and you can be in one room at a time.

## Sound
- Sharing a **window** sends only that app's sound.
- Sharing a **screen** sends every app's sound except voice chat (Discord, TeamSpeak, Mumble) and Blink itself.
- Discord open in a browser can't be told apart from other tabs, so use the Discord app.

## How the connection works
By default, public servers run by the iroh project look up invite codes and help the two PCs find each other. They see your IP
address and carry the first encrypted messages until the direct link is up. Video is never sent through
them: if no direct link is possible, Blink says so instead.

`Blink.exe --local-only` uses no outside servers at all, so its invite codes are long. It works on a home network, or over the internet
if your router forwards Blink's UDP port (`port` in `%APPDATA%\Blink\profile.json`).

## Settings
**Sharp or Smooth**: in the window's Settings. Sharp is up to 1080p. Smooth puts frame rate first: up to 720p and 7 Mbps.
If the live is choppy during a game, limit the game's frame rate a little so the graphics card isn't completely full.

`%APPDATA%\Blink\profile.json`: `name`, `max_kbps`, `fps`, `max_height`, `sound`. Quit Blink before editing it.
Video is up to 1080p at 60 fps and 12 Mbps **per viewer**, so three viewers can need about 36 Mbps of upload.
Lower `max_kbps` if your upload is slower. This file also holds your private
key, so don't share it. The log next to it is `log.txt`.

## Building
`cargo build --release` (needs Rust and the Visual Studio C++ tools). Tests: `cargo test`.
