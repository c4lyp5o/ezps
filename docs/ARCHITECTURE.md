# ezps architecture

What each part owns, what it promises the others, and why it is built that way.
[DEVELOPER.md](../DEVELOPER.md) has how to build and test.

## The module contract

Each hardware block owns its state and has a small set of operations. The bus is
the only place that connects the blocks:

- `disc`: tracks and sectors from a `.cue` with its `.bin` files, a lone `.bin`
  or an `.iso`, and the ISO 9660 files on it. Sectors are read from the file
  when they are asked for; a disc is never whole in memory.
- `cpu`: the R3000A through a `Bus` trait, with the branch delay slot, the load
  delay slot and exceptions. Tests give it a bus of their own.
- `gte`: the geometry engine, coprocessor 2, in fixed point with the hardware's
  quirks: the division's table, the far colour bug of MVMVA, the flags.
- `gpu`: the two ports, the command queue, transfers, and the picture sent to
  the television. `raster` draws triangles, rectangles and lines into the video
  memory the way the chip steps through them.
- `accel`: what the GPU asks of a real graphics chip. `hard` answers it with
  OpenGL and `glcontext` makes a context without a window. Both need the
  feature `gl`.
- `mdec`: the movie decoder, run-length codes in and blocks of pixels out.
- `spu`: 24 ADPCM voices with envelopes, noise, the echo unit, and the CD's
  sound mixed in, at 44.1 kHz.
- `cdrom`: the drive's four registers, the small processor behind them that
  answers with numbered interrupts, and CD audio and XA sound.
- `sio`: the serial port that controllers and memory cards share.
- `timer`: the three counters.
- `bus`: the memory map, interrupts, DMA, and the clock.
- `kernel`: what the BIOS does for a game, in Rust.
- `console`: `Console`, the whole machine, and the only interface that the
  command line, the window and the Android app use.
- `state`, `rewind`: save states, and the snapshots rewind steps back through.
- `cheat`: GameShark codes, and a game's list of them.
- `picture`, `video`, `fb`: fitting any picture size to 4:3, the filters, and
  the `0x00RRGGBB` surface that menus draw on.
- `pace`: holding the game to its own speed or to the screen's refresh, and the
  fast-forward speeds.
- `ui`: the launcher, browser, pause menu and settings. `App` has no window in
  it, so tests drive it; `run` gives it one. Only `app` and `gamepad` need
  `--features window`: the Android app uses the rest.

## The clock

Everything counts cycles of the processor's 33.8688 MHz clock, in `Bus::now`.
Each block says when it next has something to do. `Bus::schedule` keeps the
earliest of those in `Bus::next`, the processor runs up to it, and
`Bus::events` does all that is due.

`Console::run_frame` repeats that until the vertical blank, when `Gpu::show`
takes the picture. The video clock is a fraction of the processor's, and the
remainder is carried from line to line, so the picture and the sound do not
drift apart. A console from Europe has other line counts and runs at 49.76
pictures a second in place of 59.82.

Blocks that nobody is looking at fall behind on purpose. The sound chip and the
counters catch up when a program uses their registers, or when they are about
to interrupt.

### The idle skip

Programs spend much of their time in a short loop, waiting. When such a loop
comes back with the same registers and nothing happened that anybody could
notice, each further turn is the same, and `Cpu::turn` takes them all at once up
to the next event. The end state is the same byte for byte.

`Bus::effects` counts what somebody could notice. **Whatever changes what a
program can see must raise it**, or the skip jumps over it.

## The picture

`Gpu::vram` is the console's 1024 by 512 pixels of 16 bits. The software
drawing works there directly, with the console's fill rules, fixed-point steps,
dither and blending. It is the reference: tests compare everything else with it.

### On a graphics chip

`accel::Renderer` is the whole interface: triangle, rectangle, line, fill, copy,
upload, and the picture. `hard` holds the video memory twice:

- `fine` is drawn into. Each console pixel is 2 by 2 or 4 by 4 dots, with 8 bits
  a colour, and the mask bit beside it.
- `plain` has the console's own 16 bits. Textures and palettes are read from it.

Drawing makes `plain` and `Gpu::vram` fall behind. That is noted in tiles of 16
by 16 pixels and put right only when somebody looks there, as reading back from a
graphics chip is slow.

The finished picture is read back too, so menus, filters and screenshots do not
know the difference. Movies in 24-bit colour keep to the software path.

## The kernel

Without a BIOS file, `kernel::boot` lays out memory as a program expects to find
it, and starts the program from the disc:

| Address | Holds |
| --- | --- |
| `000000A0`, `B0`, `C0` | The three ways in; the function's number is in a register |
| `00000200`, `00000874`, `00000674` | The tables behind them: A, B and C |
| `00000C80` | The exception handler |
| `0000E000` | Control blocks: interrupt chains, process, threads, events |

Behind each entry is a short piece of MIPS code with one reserved opcode. The
processor hands that to `kernel::call`, which does the work in Rust. So a game
can patch a table, read an entry point out of it, or put its own handler in a
chain, as many do.

Two rules follow:

1. **All of the kernel's state is in the console's memory.** Save states and
   rewind hold it without any help, and a game that changes it directly is
   understood.
2. **Nothing comes out of a BIOS.** The code is ezps's own, from public
   documentation of what the functions do.

With a real BIOS file none of this is installed.

## Save states

Each block lists its fields once, in a `sync` function, and `state::Sync` either
writes them or reads them back. What is saved and what is loaded cannot drift
apart.

A state starts with a magic that has a version in it, and whether a real BIOS
was in use. A broken state changes nothing: `Console::load_state` puts back what
was there. The memory cards are left as they are now, and a game is told that
the card is another one if it changed since.

A state is the same with and without acceleration. `Gpu::settle` brings
`Gpu::vram` up to date first.

`Rewind` takes a snapshot every 6 pictures and keeps up to 30 seconds of them.
Only the newest is whole. Each older one is the bytes in which it differs from
the next.

## Decisions

| Decision | Why |
| --- | --- |
| A kernel in Rust, no BIOS file needed | You can play with nothing but your disc |
| An interpreter, not a recompiler | With the idle skip it is fast enough for a phone, and it runs the same everywhere |
| Software drawing by default | It is exact, gives the same bytes on each computer, and needs no driver |
| OpenGL, and no Vulkan | It runs well on the devices tried. `accel::Renderer` leaves room for another one |
| 2x and 4x, and no 1x | 1x would look like off |
| The default build has no window | Tests and scripts need no GUI libraries |
| Loading a state keeps the memory card | A state must not undo a save |

## Scope

Discs for one or two players with digital or analog controllers, one memory
card, American, Japanese and European consoles.
[Known gaps](../DEVELOPER.md#known-gaps) lists what is missing.
