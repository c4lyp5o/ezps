# Changelog

## [Unreleased]

## [1.0.0] - 2026-12-27

First release: a PlayStation emulator for Windows, Linux, macOS and Android,
written from scratch.

### Games

- `.cue` with its `.bin` files, a single `.bin`, `.iso` or `.img`, and
  PlayStation programs (`.exe`).
- A kernel of its own, so no BIOS file is needed; a real one can be used on a
  computer.
- Games on more than one disc: **Change disc** in the menu, and one memory card
  for all of them.
- Tekken 3 and the start of Final Fantasy IX were played. Few others were tried.
  [DEVELOPER.md](https://github.com/c4lyp5o/ezps/blob/master/DEVELOPER.md#which-games-run)
  has the details.

### Play

- **Computers:** a launcher with your recent games, a file browser, and menus
  that take the keyboard, the mouse or a gamepad. Two players with gamepads.
- **Android** (8.0 or newer): touch controls, an on-screen stick, gamepads, and
  the game carries on where you left off.
- **Acceleration**: a switch in the menu (F4 on a computer) that lets the
  graphics chip draw, 2 or 4 times as sharp. Off is the console's own picture.
- Digital and analog controllers.
- Memory cards as `.mcr` files, written within seconds. Save states freeze a
  game at any moment: four slots a game on computers, one on Android.
- Cheats: GameShark and Action Replay codes, with a list for each disc.
- Speed x2, x4 and x8. On computers, hold Tab for full speed and R to rewind up
  to 30 seconds.
- Picture filters: Scale2x, xBR, FSR 1, CRT and NTSC composite.
- Screenshots on computers.

### Command line

- Run a game without a window and write its picture (PNG), sound (WAV), memory
  card or save state. The same inputs give the same bytes. `ezps --help` lists
  every option.

### Not there yet

- No sound, gamepads or acceleration on macOS.
- `.chd`, `.pbp`, `.ecm` and `.zip` files.
- Link cable, multitap, light gun, mouse and rumble.
