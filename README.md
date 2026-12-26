# ezps

ezps plays PlayStation (PS1) games on your computer or Android phone. It is
one small program with nothing else to install, and it needs no BIOS file. You
bring the games: ezps does not come with any.

[![CI](https://github.com/c4lyp5o/ezps/actions/workflows/ci.yml/badge.svg)](https://github.com/c4lyp5o/ezps/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

> **Few games have been tried yet.** Tekken 3 and the start of Final Fantasy IX
> play well. Expect some others that do not start or show faults. See [which games run](DEVELOPER.md#which-games-run).

## What it does

- **Plays disc images.** `.cue` with its `.bin` files, a single `.bin`, `.iso`
  or `.img`, and PlayStation programs (`.exe`).
- **Works without a BIOS.** ezps has a kernel of its own. You can
  [use a real BIOS](#use-a-real-bios) instead, on a computer.
- **Sharper 3D.** Your graphics chip can draw at 2 or 4 times the console's
  sharpness.
- **Speeds games up.** Fast-forward at 2, 4 or 8 times normal speed, for the
  slow parts.
- **Keeps your progress.** Each game has its own memory card, shared by all of
  its discs. Save states freeze the game at any moment, and Android carries on
  where you left off.
- **Cheats.** Takes GameShark and Action Replay codes.
- **Rewinds.** Hold a key to go back up to 30 seconds (on a computer).
- **Picture filters.** Sharp pixels, smoothed pixel art (Scale2x, xBR), AMD
  FSR 1, an old TV (CRT) or a composite cable (NTSC).
- **Keyboard, mouse, gamepad or touch.** Digital and analog controllers, for
  two players on a computer.

## Quick start

### What you need

- A computer with Windows 10 or 11, Linux from 2022 or newer (such as Ubuntu
  22.04 or Debian 12; on arm64 from 2024, such as Ubuntu 24.04), or macOS 11 or
  newer; or an Android phone with Android 8.0 or newer.
- A game: a disc image (`.cue` with its `.bin` files, or a `.bin`, `.iso` or
  `.img`) of a game you own.

### 1. Get ezps

Pick one:

- **[Windows](#windows)**
- **[Linux](#linux)**
- **[macOS](#macos)**
- **[Android](#android)**

#### Windows

1. Open the [latest release](https://github.com/c4lyp5o/ezps/releases/latest).
2. Download `ezps-vX.Y.Z-windows-x86_64.zip`.
3. Right-click the zip, choose **Extract All**, then **Extract**.
4. Open the new folder and double-click `ezps.exe`.

Windows may say *Windows protected your PC*, because ezps is not signed by
Microsoft. Click **More info**, then **Run anyway**.

#### Linux

This gets the latest release for your PC, checks it and starts it:

```bash
VER=$(curl -fsSLI -o /dev/null -w '%{url_effective}' https://github.com/c4lyp5o/ezps/releases/latest | sed 's|.*/v||')
NAME=ezps-v${VER}-linux-$(uname -m | sed 's/aarch64/arm64/')
curl -fsSLO https://github.com/c4lyp5o/ezps/releases/download/v$VER/$NAME.tar.gz
curl -fsSLO https://github.com/c4lyp5o/ezps/releases/download/v$VER/SHA256SUMS
grep " $NAME.tar.gz\$" SHA256SUMS | sha256sum -c
tar xzf $NAME.tar.gz
./$NAME/ezps
```

You should see `ezps-v….tar.gz: OK`, then the ezps window.

Sound plays through your desktop's own player (`pacat`, `pw-cat` or `aplay`),
which most desktops already have.

#### macOS

This gets the latest release for your Mac, checks it and starts it:

```bash
VER=$(curl -fsSLI -o /dev/null -w '%{url_effective}' https://github.com/c4lyp5o/ezps/releases/latest | sed 's|.*/v||')
NAME=ezps-v${VER}-macos-$(uname -m)
curl -fsSLO https://github.com/c4lyp5o/ezps/releases/download/v$VER/$NAME.tar.gz
curl -fsSLO https://github.com/c4lyp5o/ezps/releases/download/v$VER/SHA256SUMS
grep " $NAME.tar.gz\$" SHA256SUMS | shasum -a 256 -c
tar xzf $NAME.tar.gz
./$NAME/ezps
```

You should see `ezps-v….tar.gz: OK`, then the ezps window. On macOS, ezps
has no sound, no gamepads and no acceleration for now.

#### Android

1. On your phone, open the
   [latest release](https://github.com/c4lyp5o/ezps/releases/latest).
2. Tap `ezps-vX.Y.Z-android.apk` to download it.
3. Open the download. If Android asks, allow your browser to install apps.
4. Tap **Install**, then **Open**.

### 2. Start a game

On a computer:

1. Click **Choose a game...**.
2. Go to the folder with your games: **Enter** opens a folder, **Backspace**
   goes up one.
3. Choose the `.cue` file. Without one, choose the `.bin`, `.iso` or `.img`.

On Android:

1. Tap **+ Add a game...**.
2. Hold the `.cue` file until it is marked, then tap each of its `.bin` files.
   A single `.bin`, `.iso` or `.img` needs only one tap.
3. Confirm. You should see *Copying...* with a percentage.

You should see the game start. ezps remembers it, so next time it is in the
list.

Android keeps its own copy, so a game takes its full size on your phone. To get
the space back, open the menu and choose **Remove game**. Your saves stay.

Not working? See [Not working?](#not-working)

## Play

### On a computer

| Key | Does |
| --- | --- |
| Arrows | D-pad |
| Z / X | Cross / Circle |
| A / S | Square / Triangle |
| Q / W | L1 / R1 |
| 1 / 2 | L2 / R2 |
| Enter | Start |
| Right Shift or Backspace | Select |
| F | Speed: normal, x2, x4, x8 |
| Tab (hold) | Fast-forward, as fast as your computer goes |
| R (hold) | Rewind, up to 30 seconds |
| F2 | Next picture filter |
| F3 | Analog sticks on or off |
| F4 | Acceleration: off, 2x, 4x |
| F5 / F9 | Quick save / quick load |
| F12 | Screenshot |
| Esc or P | Menu |

Menus take the arrows, Enter and Esc, or the mouse. **Controls** in the menu
lists every key.

A gamepad works without setup on Windows and Linux. The first one is player 1,
the second player 2. The four face buttons sit where they do on a PlayStation
pad: Cross at the bottom, Circle on the right, Square on the left, Triangle at
the top. **Back + Start** opens the menu. On Windows the gamepad must work as an
Xbox controller; many others have a switch or button for that.

### On Android

- **The D-pad, the four round buttons, L1, L2, R1 and R2** play the game.
- **START** and **SELECT** are the console's own buttons.
- **>>** speeds the game up. Tap it again for x4, x8 and back to normal.
- **MENU**, or your phone's Back gesture, pauses the game.

A Bluetooth or USB gamepad works too, and the touch buttons hide while you use
it.

The first game you start shows **How to play**. It is in the menu if you want
it again.

### Use the analog sticks

Some games need the sticks, some only know the D-pad.

1. Press **F3** on a computer, or open the menu on Android and choose
   **Analog stick**.
2. Do the same to turn them off.

You should see *Analog sticks: on* on a computer. On Android the D-pad becomes
a stick. With the sticks off, a gamepad's left stick works as the D-pad. If you
see *This game decides about the sticks*, the game has set them itself.

### Change the disc

1. When the game asks for the next disc, open the menu.
2. Choose **Change disc**.
3. Choose the next disc's `.cue` file. On Android, add it there if it is not in
   the list yet.

You should see the game go on by itself, or after you press the button it asks
for.

All discs of a game share one memory card when their names differ only in the
disc number, such as `Game (Disc 1).cue` and `Game (Disc 2).cue`.

## Speed up a game

Fast-forward makes the slow parts quick: walking, grinding, long intros.

1. Press **F** on a computer, or tap **>>** on Android.
2. Press or tap again to go from x2 to x4, then x8, then back to normal.

You should see the speed in the status bar (computer) or on the button
(Android). Sound is off while the game runs fast, and comes back at normal
speed. How fast it really gets depends on the game and your device.

## Save your progress

- **Memory card.** Save inside the game, as on the console. ezps writes the
  card to a file within a few seconds.
- **Save states** freeze the whole game at one moment. Open the menu and
  choose **Save state**. **Load state** goes back to it. A computer has four
  slots per game; F5 and F9 use slot 1. Android has one per game.
- **Leaving Android keeps your place.** Next time, the game starts where you
  were.

Loading a state never undoes a save on the memory card. A new version of ezps
may not read older states, so save inside the game too.

## Use cheat codes

ezps takes GameShark and Action Replay codes such as `800A1234 0063`. Look for
codes for your exact game: a Japanese or European version often needs other
ones.

1. Open the menu and choose **Cheats**, then **Add a code...**.
2. Type the code. On Android you can paste it. If a cheat has several codes,
   put a `+` between them.
3. Give it a name if you like. On a computer, type it after the code:
   `800A1234 0063 Infinite lives`.
4. Press **Enter**, or tap **Add**.

You should see it in the list with an `[x]`: it is on. Choose it to switch it
off or on. **Remove a code...** deletes one. Each disc keeps its own list.

A cheat can break a game, or end up in its save. Save a state first. If the game
misbehaves, switch the cheat off and load that state.

## Change the picture

### Make the 3D sharper

1. Open the menu.
2. Choose **Acceleration** until it says **2x** or **4x**. On a computer, **F4**
   does the same.

You should see smoother edges on people and buildings at once. Your graphics
chip now does the drawing. Movies and flat pictures stay as they are, because
the disc has them no sharper. **Off** gives the console's own picture back, and
your save states work with every setting. macOS does not have this yet.

### Use a picture filter

Open the menu and choose **Filter**, or press **F2** on a computer.

| Filter | Looks like |
| --- | --- |
| Sharp pixels | The game as drawn: square pixels. The default. |
| Scale2x | Rounder diagonals, still sharp. |
| xBR smooth | Smooth curves with clean edges. Best on 2D games. |
| FSR 1 (AMD) | AMD FidelityFX Super Resolution 1. Soft on 2D games. |
| CRT | An old TV: scanlines and a slight glow. |
| NTSC composite | A composite cable: softer edges with colour fringes. |

On a computer, filters look best at **Window size** 1280x960 or larger.

## Use a real BIOS

You do not need one. If a game does not run without it, try this on a computer:

1. Take the BIOS file of a PlayStation you own. It must be 512 KB.
2. Name it `bios.bin` and put it in the ezps folder, listed under
   [Where your files are](#where-your-files-are).
3. Start the game again.

You should see the console's own logo before the game. Delete the file to go
back. States made with a BIOS do not load without it, nor the other way round.

## Where your files are

On a computer, everything is in one folder: `%LOCALAPPDATA%\ezps` on Windows,
`~/.config/ezps` on Linux and macOS. `<game>` is the game's full file name.

| File | Where |
| --- | --- |
| Memory cards | `cards`, one `.mcr` per game, named without the disc number. Other emulators read these too. |
| Save states | `states/<game>-slot1.state` to `slot4` |
| Cheats | `cheats/<game>.cheats`, a text file with one cheat per line |
| Screenshots | `screens/<game>-0.png` and up |
| Settings | `ui.conf` |
| Your own BIOS | `bios.bin` |

A game that you rename starts with an empty card. Give its files the new name
too.

Android keeps your games and saves inside the app. Uninstalling ezps deletes
them.

## Not working?

| You see | Do this |
| --- | --- |
| *Windows protected your PC* | Click **More info**, then **Run anyway**. ezps is not signed by Microsoft. |
| macOS says ezps *cannot be opened* | You downloaded it with a browser. Run `xattr -d com.apple.quarantine ezps` in the ezps folder, or use the commands in [macOS](#macos). |
| `the cue sheet needs …, which is not next to it` | Put the `.cue` and all of its `.bin` files in one folder. On Android, pick them together. |
| `this disc has no PlayStation program on it` | The image is of another console, or only one track of the game. Choose the `.cue`. |
| `this is not a disc image: it is too short` | The file is something else, or part of it is missing. Get a clean copy. |
| A `.chd`, `.pbp`, `.ecm` or `.zip` does not appear | ezps does not read these yet. Turn it into `.cue` and `.bin` first. |
| The game stops at a black screen | Try [a real BIOS](#use-a-real-bios). If that does not help, the game does not run yet. |
| `a PlayStation BIOS has 524288 bytes, …` | `bios.bin` is not a PlayStation BIOS, or it is damaged. Replace or delete it. |
| The stick does nothing | [Turn it on](#use-the-analog-sticks). Some games only know the D-pad. |
| Gamepad does nothing on Windows | Switch it to its Xbox (XInput) mode. |
| *No acceleration: …* | Your graphics chip or its driver cannot do this. The game goes on without. |
| Something is drawn wrong with acceleration | Set **Acceleration** to **off**. |
| `this is not a state of this version of ezps` | The state is from another version. Load your save from the memory card. |
| `the state was made with another BIOS setting` | Put `bios.bin` back, or take it away, as it was when you saved. |
| *Not a code* | A code has eight digits from 0-9 and A-F, then four. Check for an O in place of a 0. |
| A cheat does nothing | The code is for another version of the game, or it only counts from the start: choose **Reset game**. |
| *Memory card not written* | The disk is full, or ezps cannot write to [its folder](#where-your-files-are). Make room, then save in the game again. |
| *No sound: …* (Linux) | Install your desktop's sound tools, for example `sudo apt install pulseaudio-utils`. |
| Android: *App not installed* | An older ezps signed with another key is on the phone. Uninstall it first. This deletes its saves. |
| The game runs slowly | Choose **Sharp pixels**, or a smaller **Window size**. Then try **Acceleration** both on and off. |

Still stuck? [Open an issue](https://github.com/c4lyp5o/ezps/issues) with
the message you see.

## How it works

ezps is written from scratch in Rust: the console's processor, its picture and
sound chips, its kernel, and its own menus. [DEVELOPER.md](DEVELOPER.md) covers
building from source, the command line, how the parts fit together and how
accurate ezps is.

## Licence

MIT. See [LICENSE](LICENSE). The FSR 1 and xBR filters come from MIT-licensed
work; their notices are in [THIRD_PARTY.md](THIRD_PARTY.md), and those of the
Rust libraries inside in [THIRD_PARTY_CRATES.txt](THIRD_PARTY_CRATES.txt).

PlayStation is a trademark of Sony Interactive Entertainment. ezps has nothing
to do with Sony.
