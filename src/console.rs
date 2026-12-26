//! The whole console: put a disc or a program in, run it a picture at a time.

use std::path::Path;

use crate::bus::{BIOS_SIZE, Bus};
use crate::cheat::{self, Code};
use crate::cpu::Cpu;
use crate::cdrom::Cdrom;
use crate::disc::Disc;
use crate::kernel;
use crate::pace::{NTSC_FPS, PAL_FPS};
use crate::sio::Input;
use crate::state::Sync;

/// Sound comes out at this rate, left and right.
pub const SAMPLE_RATE: u32 = 44_100;

pub struct Console {
    pub cpu: Cpu,
    pub bus: Bus,
    /// What it was started with, to start it again.
    bios: Option<Vec<u8>>,
    exe: Option<Vec<u8>>,
    cheats: Vec<Code>,
    /// Pictures since the start.
    pub frames: u64,
}

const MAGIC: [u8; 8] = *b"ezps\0\0\0\x02";

impl Console {
    /// Start a disc. With a BIOS the console starts as the real one does;
    /// without, the game starts at once on the built-in kernel.
    pub fn new(disc: Option<Disc>, bios: Option<Vec<u8>>) -> Result<Self, String> {
        if let Some(b) = &bios
            && b.len() != BIOS_SIZE
        {
            return Err(format!("a PlayStation BIOS has {BIOS_SIZE} bytes, and this file has {}", b.len()));
        }
        if disc.is_none() && bios.is_none() {
            return Err("there is nothing to play: no disc and no BIOS".into());
        }
        Self::start(disc, bios, None)
    }

    /// Start a program (`.exe`, `.ps-exe`), perhaps with a disc in the drive.
    pub fn program(exe: &[u8], disc: Option<Disc>) -> Result<Self, String> {
        Self::start(disc, None, Some(exe.to_vec()))
    }

    fn start(disc: Option<Disc>, bios: Option<Vec<u8>>, exe: Option<Vec<u8>>) -> Result<Self, String> {
        let bus = Bus::new(bios.clone().map(Vec::into_boxed_slice));
        let mut console = Self { cpu: Cpu::new(), bus, bios, exe, cheats: Vec::new(), frames: 0 };
        console.bus.cd = Cdrom::new(disc);
        console.boot()?;
        console.bus.sio.pads[0].plugged = true;
        Ok(console)
    }

    /// Load the program into a console that was just switched on.
    fn boot(&mut self) -> Result<(), String> {
        let Self { cpu, bus, .. } = self;
        if let Some(exe) = &self.exe {
            kernel::boot(bus, cpu, exe, None)?;
        } else if bus.kernel {
            let d = bus.cd.disc.as_ref().ok_or("there is no disc in the console")?;
            let boot = d.boot().ok_or("this disc has no PlayStation program on it")?;
            let entry = d.find(&boot.path).ok_or_else(|| format!("the disc names {} but does not have it", boot.path))?;
            let exe = d.file(&entry);
            kernel::boot(bus, cpu, &exe, Some(&boot))?;
        }
        bus.schedule();
        Ok(())
    }

    /// Press the reset button. The disc and the memory cards stay in.
    pub fn reset(&mut self) -> Result<(), String> {
        let mut bus = Bus::new(self.bios.clone().map(Vec::into_boxed_slice));
        bus.cd = Cdrom::new(self.bus.cd.disc.take());
        for (new, old) in bus.sio.cards.iter_mut().zip(&mut self.bus.sio.cards) {
            new.insert(std::mem::take(&mut old.data));
            new.writes = old.writes;
        }
        for (new, old) in bus.sio.pads.iter_mut().zip(&self.bus.sio.pads) {
            new.plugged = old.plugged;
        }
        bus.spu.capture = self.bus.spu.capture;
        bus.gpu.set_hard(self.bus.gpu.take_hard());
        (self.bus, self.cpu, self.frames) = (bus, Cpu::new(), 0);
        self.boot()
    }

    /// Open the lid and put another disc in.
    pub fn change_disc(&mut self, disc: Disc) {
        self.bus.cd.change_disc(Some(disc), self.bus.now);
        self.bus.schedule();
    }

    /// Open what is in a file: a program or a disc image.
    pub fn open(path: &Path, bios: Option<Vec<u8>>) -> Result<Self, String> {
        let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
        if matches!(&ext[..], "exe" | "psexe" | "ps-exe" | "psx") {
            let exe = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
            return Self::program(&exe, None);
        }
        Self::new(Some(Disc::open(path)?), bios)
    }

    /// Run until the next picture is done. It is in `bus.gpu.frame`.
    pub fn run_frame(&mut self) {
        self.frames += 1;
        let Self { cpu, bus, cheats, .. } = self;
        if !cheats.is_empty() {
            cheat::apply(cheats, bus);
        }
        bus.frame_done = false;
        while !bus.frame_done {
            while bus.now < bus.next {
                cpu.step(bus);
            }
            bus.events();
        }
        bus.run_spu();
        bus.schedule();
    }

    pub fn set_input(&mut self, player: usize, input: Input) {
        self.bus.sio.pads[player].input = input;
    }

    /// The sound made since the last call.
    pub fn take_sound(&mut self) -> Vec<i16> {
        std::mem::take(&mut self.bus.spu.out)
    }

    /// [`Self::take_sound`], added to `out`.
    pub fn drain_into(&mut self, out: &mut Vec<i16>) {
        out.append(&mut self.bus.spu.out);
    }

    /// Whether to keep the sound at all.
    pub fn set_capture(&mut self, on: bool) {
        self.bus.spu.capture = on;
    }

    /// Use these cheats and no others.
    pub fn set_cheats(&mut self, codes: Vec<Code>) {
        self.cheats = codes;
    }

    /// The picture, 0x00RRGGBB row by row, and its width and height.
    pub fn picture(&self) -> (&[u32], usize, usize) {
        let f = &self.bus.gpu.frame;
        (&f.pixels, f.w, f.h)
    }

    /// Bring [`Self::picture`] up to date, before a look at it. Needed only
    /// with acceleration.
    pub fn fetch(&mut self) {
        self.bus.gpu.fetch();
    }

    /// Draw on the graphics chip, `scale` times finer (see [`crate::accel`]).
    /// 0 draws as the console does, and so does an error.
    pub fn accelerate(&mut self, scale: u32) -> Result<(), String> {
        self.bus.gpu.accelerate(scale)
    }

    pub fn pal(&self) -> bool {
        self.bus.gpu.pal()
    }

    /// Pictures a second at the console's own speed.
    pub fn fps(&self) -> f64 {
        if self.pal() { PAL_FPS } else { NTSC_FPS }
    }

    fn sync(&mut self, s: &mut Sync) {
        let mut magic = MAGIC;
        let mut kernel = self.bus.kernel;
        crate::fields!(s, magic, kernel);
        if magic != MAGIC {
            s.fail("this is not a state of this version of ezps");
        } else if kernel != self.bus.kernel {
            s.fail("the state was made with another BIOS setting");
        }
        self.cpu.sync(s);
        self.bus.sync(s);
    }

    pub fn save_state(&mut self) -> Vec<u8> {
        self.bus.gpu.settle();
        let mut s = Sync::Write(Vec::with_capacity(4 << 20));
        self.sync(&mut s);
        s.into_bytes()
    }

    /// Go back to a state. One that is broken changes nothing. The memory
    /// cards stay as they are now: a state must not undo a save.
    pub fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        let before = self.save_state();
        let cards = self.bus.sio.cards.clone();
        let result = self.read_state(data);
        if result.is_err() {
            self.read_state(&before).expect("a state just made is good");
        }
        for (card, now) in self.bus.sio.cards.iter_mut().zip(cards) {
            card.writes = now.writes;
            if card.data != now.data {
                // The game notices that it is another card.
                card.insert(now.data);
            }
        }
        self.bus.spu.out.clear();
        self.bus.schedule();
        result
    }

    fn read_state(&mut self, data: &[u8]) -> Result<(), String> {
        let mut s = Sync::reader(data);
        self.sync(&mut s);
        s.finish()
    }
}

#[cfg(test)]
impl Console {
    /// A console with a tiny program that counts at 80020000h for ever.
    pub(crate) fn sample() -> Self {
        Self::program(&sample_exe(), None).unwrap()
    }
}

/// A program that counts at 80020000h for ever.
#[cfg(test)]
pub(crate) fn sample_exe() -> Vec<u8> {
    let mut exe = vec![0; 0x1000];
    exe[..8].copy_from_slice(b"PS-X EXE");
    let here = 0x8001_0000u32;
    for (at, v) in [(0x10, here), (0x18, here), (0x1c, 0x800), (0x30, 0x801f_ff00)] {
        exe[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
    // lui t0, 8002h; again: lw t1, (t0); nop; addiu t1, t1, 1; b again; sw t1, (t0)
    let code = [0x3c08_8002u32, 0x8d09_0000, 0, 0x2529_0001, 0x1000_fffc, 0xad09_0000];
    for (i, op) in code.iter().enumerate() {
        exe[0x800 + i * 4..][..4].copy_from_slice(&op.to_le_bytes());
    }
    exe
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disc::image;
    use crate::sio::Card;

    #[test]
    fn reset_starts_again_and_keeps_the_cards() {
        let disc = Disc::from_bytes(image(&[("PSX.EXE;1", &sample_exe())])).unwrap();
        let mut c = Console::new(Some(disc), None).unwrap();
        c.bus.sio.cards[0].insert(Card::blank());
        c.bus.sio.cards[0].write_sector(100, &[7; 128]);
        c.run_frame();
        let first = c.bus.peek(0x8002_0000);
        assert!(first > 1000);
        c.run_frame();
        c.reset().unwrap();
        assert_eq!((c.frames, c.bus.peek(0x8002_0000)), (0, 0));
        assert_eq!((c.bus.sio.cards[0].data[12800], c.bus.sio.cards[0].writes), (7, 1));
        c.run_frame();
        assert_eq!(c.bus.peek(0x8002_0000), first);
    }

    #[test]
    fn a_state_does_not_undo_a_save_on_the_card() {
        let mut c = Console::sample();
        c.bus.sio.cards[0].insert(Card::blank());
        let state = c.save_state();
        c.bus.sio.cards[0].write_sector(100, &[7; 128]);
        c.load_state(&state).unwrap();
        let card = &c.bus.sio.cards[0];
        assert_eq!((card.data[12800], card.writes, card.is_new()), (7, 1, true));
    }

    #[test]
    fn cheats_hold_a_value() {
        let mut c = Console::sample();
        c.set_cheats(vec![Code { kind: 0x80, addr: 0x2_1000, value: 99 }]);
        c.run_frame();
        assert_eq!(c.bus.peek(0x8002_1000), 99);
    }
}
