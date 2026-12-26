//! The command line: play a disc without a window, for tests and pictures.

use std::io::Write;
use std::path::{Path, PathBuf};

use ezps::console::{Console, SAMPLE_RATE};
use ezps::picture::write_png;
use ezps::raster::VRAM_W;
use ezps::sio::Input;

const HELP: &str = "\
ezps, a PlayStation emulator

  ezps                      open the window
  ezps FILE                 play a .cue, .bin, .iso or a PlayStation .exe
  ezps [options] FILE       play without a window, for tests and pictures

Options:
  --frames N       run N pictures, then stop (600)
  --bios FILE      start with a real BIOS (512 KB) instead of the built-in kernel
  --disc FILE      the disc in the drive, when FILE is an .exe
  --press F:NAME   press a button at picture F for 6 pictures, as 120:start
  --screenshot P   save the last picture as a PNG
  --vram P         save the video memory as a PNG
  --wav P          save the sound
  --card P         memory card in slot 1
  --state P        start from a saved state
  --save-state P   save a state at the end
  --quiet          don't show what the game prints
  --version, --help
";

fn main() {
    if let Err(e) = run() {
        eprintln!("ezps: {e}");
        std::process::exit(1);
    }
}

fn wav(path: &Path, sound: &[i16]) -> Result<(), String> {
    let bytes = sound.len() as u32 * 2;
    let mut out = b"RIFF".to_vec();
    out.extend((36 + bytes).to_le_bytes());
    out.extend(b"WAVEfmt \x10\0\0\0\x01\0\x02\0");
    out.extend(SAMPLE_RATE.to_le_bytes());
    out.extend((SAMPLE_RATE * 4).to_le_bytes());
    out.extend(b"\x04\0\x10\0data");
    out.extend(bytes.to_le_bytes());
    out.extend(sound.iter().flat_map(|v| v.to_le_bytes()));
    write(path, &out)
}

fn read(path: &Path) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))
}

fn write(path: &Path, data: &[u8]) -> Result<(), String> {
    std::fs::write(path, data).map_err(|e| format!("{}: {e}", path.display()))
}

fn button(name: &str) -> Option<u16> {
    let names = [
        "select", "l3", "r3", "start", "up", "right", "down", "left", "l2", "r2", "l1", "r1", "triangle", "circle", "cross",
        "square",
    ];
    names.iter().position(|n| *n == name).map(|i| 1 << i)
}

fn run() -> Result<(), String> {
    let all: Vec<String> = std::env::args().skip(1).collect();
    // Without options it is the window that is wanted.
    #[cfg(feature = "window")]
    if all.len() < 2 && !all.iter().any(|a| a.starts_with('-')) {
        return ezps::ui::app::run(all.first().map(Path::new));
    }
    let mut args = all.into_iter();
    let mut file = None;
    let mut frames = 600u32;
    let mut quiet = false;
    let mut presses = Vec::new();
    let mut disc = None;
    let [mut bios, mut screenshot, mut vram, mut sound, mut card, mut state, mut save] = [const { None::<PathBuf> }; 7];
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            "--help" | "-h" => {
                print!("{HELP}");
                return Ok(());
            }
            "--version" => {
                println!("ezps {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "--frames" => frames = value()?.parse().map_err(|_| "--frames needs a number")?,
            "--press" => {
                let v = value()?;
                let press = v.split_once(':').and_then(|(f, b)| Some((f.parse::<u32>().ok()?, button(b)?)));
                presses.push(press.ok_or(format!("--press: {v} is not PICTURE:BUTTON"))?);
            }
            "--quiet" => quiet = true,
            "--disc" => disc = Some(PathBuf::from(value()?)),
            "--bios" => bios = Some(value()?.into()),
            "--screenshot" => screenshot = Some(value()?.into()),
            "--vram" => vram = Some(value()?.into()),
            "--wav" => sound = Some(value()?.into()),
            "--card" => card = Some(value()?.into()),
            "--state" => state = Some(value()?.into()),
            "--save-state" => save = Some(value()?.into()),
            _ if arg.starts_with('-') => return Err(format!("there is no option {arg}")),
            _ => file = Some(PathBuf::from(arg)),
        }
    }
    let Some(file) = file else {
        print!("{HELP}");
        return Ok(());
    };
    let bios = bios.map(|p| read(&p)).transpose()?;
    let mut console = match disc {
        Some(d) => Console::program(&read(&file)?, Some(ezps::disc::Disc::open(&d)?))?,
        None => Console::open(&file, bios)?,
    };
    if let Some(p) = &card {
        let data = if p.exists() { read(p)? } else { ezps::sio::Card::blank() };
        console.bus.sio.cards[0].insert(data);
    }
    if let Some(p) = &state {
        console.load_state(&read(p)?)?;
    }
    let mut samples = Vec::new();
    for frame in 0..frames {
        let buttons = presses.iter().filter(|(f, _)| (*f..f + 6).contains(&frame)).fold(0, |v, (_, b)| v | b);
        console.set_input(0, Input { buttons, ..Input::default() });
        console.run_frame();
        let s = console.take_sound();
        if sound.is_some() {
            samples.extend(s);
        }
        let text = std::mem::take(&mut console.bus.tty);
        if !quiet {
            std::io::stdout().write_all(&text).map_err(|e| e.to_string())?;
        }
    }
    if let Some(p) = &card
        && console.bus.sio.cards[0].writes > 0
    {
        write(p, &console.bus.sio.cards[0].data)?;
    }
    if let Some(p) = &screenshot {
        let (pixels, w, _) = console.picture();
        write_png(p, pixels, w)?;
    }
    if let Some(p) = &vram {
        let wide = |p: u16| [16, 8, 0].iter().enumerate().fold(0, |v, (i, s)| v | (p as u32 >> (i * 5) & 31) << 3 << s);
        let pixels: Vec<u32> = console.bus.gpu.vram.iter().map(|&p| wide(p)).collect();
        write_png(p, &pixels, VRAM_W)?;
    }
    if let Some(p) = &sound {
        wav(p, &samples)?;
    }
    if let Some(p) = &save {
        write(p, &console.save_state())?;
    }
    Ok(())
}
