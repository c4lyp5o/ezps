# ezps developer guide

How to build ezps, test it, find your way around the code and cut a release.
[README.md](README.md) is for players.

## Build from source

You need [Rust](https://rustup.rs), the current stable release. On Linux you
also need the window libraries:

```bash
sudo apt install pkg-config libx11-dev libxcursor-dev libxrandr-dev libxi-dev libxkbcommon-dev libwayland-dev
```

Build and start the window:

```bash
cargo build --release --features window
./target/release/ezps
```

`ezps game.cue` starts a game straight away.

### Without a window

The default build has no window and no GUI libraries. It runs a game for a
number of pictures and writes what it made:

```bash
cargo build --release
./target/release/ezps --frames 600 --press 120:start --screenshot p.png --wav s.wav game.cue
```

The same inputs give the same bytes, every time. What a program prints goes to
the terminal. Save states work here too:

```bash
./target/release/ezps --frames 600 --save-state s.state game.cue
./target/release/ezps --frames 5 --state s.state --screenshot p.png game.cue
```

### Android

You need the Android SDK with NDK 27, JDK 17 or newer, Gradle 8.14 and
[cargo-ndk](https://github.com/bbqsrc/cargo-ndk).

1. Add the Android targets and cargo-ndk:

   ```bash
   rustup target add aarch64-linux-android x86_64-linux-android
   cargo install cargo-ndk --locked
   ```

2. Build the APK:

   ```bash
   cd android
   gradle assembleRelease
   ```

You should see `BUILD SUCCESSFUL`. The APK is
`android/app/build/outputs/apk/release/app-release.apk`. Gradle runs cargo-ndk
first, for 64-bit Arm phones and x86_64 emulators.

The APK is signed with your own key when `android/keystore.properties`
exists. It names the key file and its passwords, one per line:
`storeFile=/home/you/keys/upload.jks`, `storePassword=…`, `keyAlias=…`,
`keyPassword=…`. Without it the APK is signed with your debug key. Git
ignores both files.

### Command line

Any option makes ezps run without a window, also in a window build.

| Option | Does |
| --- | --- |
| `FILE` | The game: `.cue`, `.bin`, `.iso`, `.img` or a PlayStation `.exe` |
| `--frames N` | Pictures to run (default 600) |
| `--bios FILE` | Start with a real BIOS (512 KB) instead of the built-in kernel |
| `--disc FILE` | The disc in the drive, when `FILE` is an `.exe` |
| `--press F:NAME` | Press a button at picture F, for 6 pictures. Can be given again. Names: `up`, `down`, `left`, `right`, `cross`, `circle`, `square`, `triangle`, `l1`, `l2`, `l3`, `r1`, `r2`, `r3`, `start`, `select` |
| `--screenshot PATH` | Write the last picture as a PNG |
| `--vram PATH` | Write the whole video memory as a PNG |
| `--wav PATH` | Write the sound as a stereo 44,100 Hz WAV |
| `--card PATH` | The memory card in slot 1. Made if it is not there, written back if the game saved |
| `--state PATH` | Start from a save state |
| `--save-state PATH` | Write a save state after the last picture |
| `--quiet` | Do not show what the game prints |
| `--version`, `--help` | Print the version, or the options |

## Test

```bash
cargo test
cargo test --features window
cargo clippy --all-targets -- -D warnings
cargo clippy --all-targets --features window -- -D warnings
```

The Android app's logic is plain Rust and its tests run on any computer:

```bash
cd android
cargo test
cargo clippy --all-targets -- -D warnings
cargo clippy --target aarch64-linux-android -- -D warnings
```

`EZPS_PREVIEW=folder cargo test every_screen` there writes each screen of the
app as a PNG, to look at.

The tests build their own discs and programs. Never commit a game, a BIOS, or
anything made from one. Two fixtures come from elsewhere:

| File | Holds |
| --- | --- |
| `tests/data/r3000_sample.bin` | A sample of the SingleStepTests R3000 vectors (`tools/r3000_sample.py`) |
| `tests/data/gte_console.bin` | What a real console's geometry engine answered (`tools/gte_sample.py`) |

`examples/make_disc.rs` puts files on a small disc image, and
`examples/compare.rs` counts the pixels that differ between two pictures.

CI runs the first four on Linux, Windows and macOS, and the Android ones on
Linux.

## How the code fits together

This is the short version. [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) has
what each part promises the others, and why.

| Module | Holds |
| --- | --- |
| `console` | `Console`: the whole machine, as the front ends see it |
| `cpu` | The R3000A processor, through a small `Bus` trait, and the idle skip |
| `gte` | The geometry engine |
| `bus` | Memory map, DMA, interrupts, and the clock that calls every part |
| `gpu`, `raster` | The picture chip's commands, and drawing them |
| `accel`, `hard`, `glcontext` | The same drawing on the computer's graphics chip, behind the feature `gl` |
| `mdec` | The movie decoder |
| `spu` | The sound chip: 24 voices, reverb |
| `cdrom`, `disc` | The drive, and disc images |
| `sio` | Controllers and memory cards |
| `timer` | The three timers |
| `kernel` | What the BIOS does for a game, written for ezps |
| `state`, `rewind` | Save states, and the snapshots rewind steps back through |
| `cheat` | GameShark codes, and a game's list of them |
| `picture`, `video`, `fb` | Fitting any picture size to 4:3, the filters, the surface menus draw on |
| `pace` | Holding the game to its speed or to the screen's refresh |
| `ui` | The menus and front end; `gamepad` and `app` behind `--features window` |

`android/` is a separate Cargo workspace and Gradle project.
`android/src/app.rs` is the whole app as a state machine with no Android in
it. `layout` places the touch buttons, `overlay` draws them, `store` keeps
files, and `platform` is the Android side. `EzActivity.java` adds full screen,
the file picker and the Back button.

### Acceleration

`accel::Renderer` is what the GPU asks of a graphics chip, and `hard` does it
with OpenGL: ES 3.0 through EGL on Android and Linux, 3.3 through WGL on
Windows, none on macOS. It has no window. The finished picture is read back, so
the menus and filters are the same with and without it.

The graphics chip has the video memory then, and `Gpu::vram` is behind.
`Gpu::settle` brings it up to date: for a save state, or when a game reads or
writes there. A state holds nothing of the chip, so it works with every setting.
Call `Console::fetch` before `Console::picture`.

Differences from the software drawing, all wanted: no dither, 8 bits a colour,
and both fields of a 480-line picture. Corners still sit on whole pixels, as the
console has them, so far things shake as much as they did.

The tests compare it with the software drawing. They pass over a computer
without OpenGL and say so; set `EZPS_NEED_GL=1` to make that a failure.

### Timing

Everything counts cycles of the 33.8688 MHz processor clock. Each part says
when it next has something to do, and the processor runs until the first of
those moments. Drawing takes about as long as on the console.

A short loop that comes back with the same registers, and did nothing anybody
could notice, only waits. ezps skips whole turns of it up to the next event.
The result is the same byte for byte.

### The kernel

A disc's program expects the BIOS to be there. `kernel` puts the tables and
entry points where programs look for them in memory, and runs the functions
in Rust. All of its state is in the console's memory, in the layouts that
programs know, as some of them change those directly. With a real BIOS file
none of this is used.

### Save states

`Console::save_state` returns every part's fields, after a magic with a version
in it and whether a real BIOS was in use. `Console::load_state` refuses
anything else, cut-off or trailing data, and then leaves the console as it was.
The memory cards stay as they are now: a state must not undo a save. The disc is
not in a state, nor which disc it was. When a field changes, raise the last
byte of `MAGIC` in `src/console.rs`.

## Which games run

ezps reads a disc's `SYSTEM.CNF`, loads the program it names and starts it on
the built-in kernel. No game is refused by name, but few have been tried.

### Games tried

| Game | How far |
| --- | --- |
| Tekken 3 (USA) | Movie, menus, whole fights, memory card |
| Final Fantasy IX (USA), disc 1 | Movies, title, first rooms, naming Zidane |

Both start on ezps's own kernel. The SCPH-1001 BIOS was tried with Tekken 3, and
OpenBIOS with Final Fantasy IX. A fight in Tekken 3 runs at about 140 pictures a
second on the server of the table below.

With 480 lines a television shows every other line at a time. `Gpu::show` keeps
the lines that did not move and fills the others from their neighbours, so
motion has no combs.

### Accuracy

| Check | Result |
| --- | --- |
| SingleStepTests R3000 (the sample) | all pass |
| Geometry engine against a console's log | all pass |

[ps1-tests](https://github.com/JaCzekanski/ps1-tests) come with pictures taken
from a console. Dots that differ:

| Test | Dots |
| --- | --- |
| clipping, clut-cache, quad, rectangles, texture-flip, texture-overflow, triangle, uv-interpolation, vram-to-vram-overlap | 0 |
| transparency | 0 in the drawn part |
| lines | 64, of a colour the test never sets |
| movie decoder, 4 bit / 8 bit | 18 / 3, by a step or two |
| movie decoder, 15 bit | 15,500, by one step |

### Known gaps

- No `.chd`, `.pbp`, `.ecm`, `.m3u` or subchannel (`.sbi`) files.
- The movie decoder's rounding is off by one step in places. In the tests that
  read its output without DMA some dots differ by more.
- Nobody has played on the macOS and Linux arm64 builds yet: only the automatic
  tests run there.
- No link cable, multitap, light gun, mouse or rumble.
- Acceleration: textures made by drawing are read at the console's own size, and
  there is none on macOS.

## Speed

One core of a small cloud server, without a window. A console makes 60
pictures a second.

```bash
cargo run --release --example bench
```

| Workload | Pictures a second |
| --- | --- |
| Processor busy all the time | 286 |
| Program waiting | 2,680 |
| 1,200 flat triangles | 889 |
| 1,200 textured and lit triangles | 361 |
| The same, half see-through | 246 |
| Processor busy, and the textured triangles | 169 |

## Release

1. Set the new version in `Cargo.toml` and `android/Cargo.toml`, then refresh
   the lockfiles:

   ```bash
   cargo update -p ezps --offline
   (cd android && cargo update -p ezps -p ezps-android --offline)
   ```

2. If a dependency changed since the last release, write its licence texts
   anew: `python3 tools/crate_notices.py`.
3. In `CHANGELOG.md`, move what is under `## [Unreleased]` to a new
   `## [X.Y.Z] - YYYY-MM-DD` section. It becomes the release notes.
4. Build every platform without publishing: run the **release** workflow by
   hand from the Actions tab, or:

   ```bash
   gh workflow run release.yml --ref master
   ```

5. When it passes, tag and push:

   ```bash
   git tag vX.Y.Z
   git push origin vX.Y.Z
   ```

You should see a release with Windows, Linux (x86_64 and arm64), macOS (Arm and
Intel) and Android files, plus `SHA256SUMS`. The APK is signed with your key
when the four `ANDROID_…` secrets named in `release.yml` are set.
