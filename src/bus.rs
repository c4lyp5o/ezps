//! What connects the hardware: the memory map, interrupts, DMA, and the
//! clock that says which block has something to do next.

use crate::cdrom::Cdrom;
use crate::cpu::{self, Cpu};
use crate::gpu::Gpu;
use crate::kernel;
use crate::mdec::Mdec;
use crate::sio::Sio;
use crate::spu::Spu;
use crate::state::Sync;
use crate::timer::Timer;

/// Processor cycles in a second.
pub const CLOCK: u64 = 33_868_800;
pub const RAM_SIZE: usize = 0x20_0000;
pub const BIOS_SIZE: usize = 0x8_0000;
const NEVER: u64 = u64::MAX;

pub mod irq {
    pub const VBLANK: u32 = 0;
    pub const GPU: u32 = 1;
    pub const CDROM: u32 = 2;
    pub const DMA: u32 = 3;
    pub const TIMER0: u32 = 4;
    pub const PAD: u32 = 7;
    pub const SPU: u32 = 9;
}

/// The video clock against the processor's, times 451584.
const VIDEO: [u64; 2] = [715_909, 709_379];
const VIDEO_DEN: u64 = 451_584;
/// Video clocks in a line, and where in it the picture has ended.
const LINE: [u64; 2] = [3413, 3406];
const LINE_SHOWN: u64 = 2560;

#[derive(Clone, Copy, Default)]
struct Channel {
    base: u32,
    block: u32,
    control: u32,
    /// Words that are still to go.
    left: u32,
    active: bool,
}

const TO_DEVICE: u32 = 1;
const BACKWARD: u32 = 2;
const START: u32 = 1 << 24;
const TRIGGER: u32 = 1 << 28;

pub struct Bus {
    pub ram: Box<[u32; RAM_SIZE / 4]>,
    pub scratch: [u32; 256],
    pub bios: Box<[u8]>,
    /// The bus answers the calls of the kernel that is written in Rust.
    pub kernel: bool,
    /// Now, in processor cycles, and when [`Bus::events`] must run.
    pub now: u64,
    pub next: u64,
    /// See [`cpu::Bus::effects`].
    effects: u64,
    /// The address each word of the instruction cache holds.
    cache: [u32; 1024],
    pub irq_stat: u32,
    pub irq_mask: u32,
    /// Bit 10 while an interrupt waits.
    irq_line: u32,

    pub gpu: Gpu,
    pub spu: Spu,
    pub cd: Cdrom,
    pub mdec: Mdec,
    pub sio: Sio,
    pub timers: [Timer; 3],
    dma: [Channel; 7],
    dma_enable: u32,
    dma_irq: u32,
    dma_done: [u64; 7],
    list_at: u64,
    mdec_at: u64,
    gpu_busy: u64,
    cd_line: bool,

    line: u32,
    line_part: u64,
    line_at: u64,
    in_hblank: bool,
    /// A picture is ready in `gpu.frame`.
    pub frame_done: bool,
    memory_control: [u32; 9],
    ram_size: u32,
    cache_control: u32,
    sio1: [u16; 8],
    /// What programs print.
    pub tty: Vec<u8>,
}

const NOTHING: u32 = u32::MAX;

impl Bus {
    pub fn new(bios: Option<Box<[u8]>>) -> Self {
        let kernel = bios.is_none();
        let mut bus = Self {
            ram: vec![0u32; RAM_SIZE / 4].into_boxed_slice().try_into().unwrap(),
            scratch: [0; 256],
            bios: bios.unwrap_or_else(kernel::rom),
            kernel,
            now: 0,
            next: 0,
            effects: 0,
            cache: [NOTHING; 1024],
            irq_stat: 0,
            irq_mask: 0,
            irq_line: 0,
            gpu: Gpu::new(),
            spu: Spu::new(),
            cd: Cdrom::new(None),
            mdec: Mdec::default(),
            sio: Sio::default(),
            timers: [Timer::default(); 3],
            dma: [Channel::default(); 7],
            dma_enable: 0x0765_4321,
            dma_irq: 0,
            dma_done: [NEVER; 7],
            list_at: NEVER,
            mdec_at: NEVER,
            gpu_busy: 0,
            cd_line: false,
            line: 0,
            line_part: 0,
            line_at: 2152,
            in_hblank: true,
            frame_done: false,
            memory_control: [
                0x1f00_0000, 0x1f80_2000, 0x0013_243f, 0x0000_3022, 0x0013_243f, 0x2009_31e1, 0x0002_0843, 0x0007_0777,
                0x0003_1125,
            ],
            ram_size: 0xb88,
            cache_control: 0x1e988,
            sio1: [0; 8],
            tty: Vec::new(),
        };
        for n in 0..3 {
            bus.set_timer_rate(n);
        }
        bus.schedule();
        bus
    }

    // ---- interrupts ----------------------------------------------------------

    pub fn raise(&mut self, n: u32) {
        self.irq_stat |= 1 << n;
        self.set_line();
    }

    pub fn set_line(&mut self) {
        self.irq_line = ((self.irq_stat & self.irq_mask != 0) as u32) << 10;
    }

    fn cd_changed(&mut self) {
        let line = self.cd.irq();
        if line && !self.cd_line {
            self.raise(irq::CDROM);
        }
        self.cd_line = line;
    }

    // ---- the clock -----------------------------------------------------------

    pub fn schedule(&mut self) {
        let timers = self.timers.iter().map(Timer::next).min().unwrap();
        let dma = self.dma_done.iter().copied().min().unwrap();
        self.next = self
            .line_at
            .min(self.cd.next())
            .min(self.spu.next())
            .min(self.sio.next())
            .min(self.list_at)
            .min(self.mdec_at)
            .min(timers)
            .min(dma);
    }

    /// Do everything that is due by now.
    pub fn events(&mut self) {
        self.effects += 1;
        while self.next <= self.now {
            let now = self.now;
            if self.cd.next() <= now {
                self.cd.run(now);
                self.cd_changed();
            }
            if self.spu.next() <= now {
                self.run_spu();
            }
            if self.sio.next() <= now {
                self.sio.run(now);
                if std::mem::take(&mut self.sio.raise) {
                    self.raise(irq::PAD);
                }
            }
            for n in 0..3 {
                if self.timers[n].next() <= now {
                    self.run_timer(n);
                }
            }
            for n in 0..7 {
                if self.dma_done[n] <= now {
                    self.dma_done[n] = NEVER;
                    self.finish_dma(n);
                }
            }
            if self.list_at <= now {
                self.run_gpu_dma();
            }
            if self.mdec_at <= now {
                self.run_mdec();
            }
            while self.line_at <= now {
                self.next_line();
            }
            self.schedule();
        }
    }

    pub fn run_spu(&mut self) {
        self.spu.run(self.now, &mut self.cd.audio);
        if std::mem::take(&mut self.spu.irq) {
            self.raise(irq::SPU);
        }
    }

    /// The next line starts, or the part of it that shows nothing.
    fn next_line(&mut self) {
        let pal = self.gpu.pal() as usize;
        self.in_hblank = !self.in_hblank;
        let clocks = if self.in_hblank { LINE[pal] - LINE_SHOWN } else { LINE_SHOWN };
        self.line_part += clocks * VIDEO_DEN;
        self.line_at += self.line_part / VIDEO[pal];
        self.line_part %= VIDEO[pal];

        self.run_timer(0);
        if self.in_hblank {
            if self.timers[1].source() & 1 != 0 && !self.timers[1].paused && self.timers[1].advance(1) {
                self.raise(irq::TIMER0 + 1);
            }
            self.gate_timer(0, true);
            return;
        }
        self.gate_timer(0, false);
        let (last, total) = self.gpu.lines();
        self.line += 1;
        if self.line >= total {
            self.line = 0;
            self.gpu.in_vblank = false;
            self.gpu.next_field();
            self.run_timer(1);
            self.gate_timer(1, false);
        }
        self.gpu.next_line(self.line);
        if self.line >= last && !self.gpu.in_vblank {
            self.gpu.in_vblank = true;
            self.gpu.show();
            self.frame_done = true;
            self.raise(irq::VBLANK);
            self.run_timer(1);
            self.gate_timer(1, true);
        }
    }

    // ---- counters --------------------------------------------------------------

    /// A blank that timer `n` can follow starts, or ends.
    fn gate_timer(&mut self, n: usize, blank: bool) {
        let t = &mut self.timers[n];
        let Some(mode) = t.sync_mode() else { return };
        if blank && matches!(mode, 1 | 2) {
            t.reset_count();
        }
        match mode {
            0 => t.paused = blank,
            2 => t.paused = !blank,
            // Free from the first blank on.
            3 if blank => t.paused = false,
            _ => {}
        }
    }

    fn run_timer(&mut self, n: usize) {
        if self.timers[n].run(self.now) {
            self.raise(irq::TIMER0 + n as u32);
        }
    }

    fn set_timer_rate(&mut self, n: usize) {
        let video = VIDEO[self.gpu.pal() as usize];
        let t = &mut self.timers[n];
        let (num, den) = match (n, t.source()) {
            (0, 1 | 3) => (video, VIDEO_DEN * self.gpu.dot() as u64),
            (1, 1 | 3) => (0, 1),
            (2, 2 | 3) => (1, 8),
            _ => (1, 1),
        };
        t.set_rate(num, den);
    }

    fn write_timer(&mut self, a: u32, v: u32) {
        let n = (a >> 4 & 3) as usize;
        if n == 3 {
            return;
        }
        self.run_timer(n);
        self.timers[n].write(a >> 2 & 3, v);
        if a >> 2 & 3 == 1 {
            self.set_timer_rate(n);
            let blank = if n == 0 { self.in_hblank } else { self.gpu.in_vblank };
            let t = &mut self.timers[n];
            t.paused = match (n, t.sync_mode()) {
                (_, None) => false,
                (2, Some(mode)) => matches!(mode, 0 | 3),
                (_, Some(0)) => blank,
                (_, Some(2)) => !blank,
                (_, Some(mode)) => mode == 3,
            };
        }
    }

    // ---- DMA -----------------------------------------------------------------

    fn read_dma(&self, a: u32) -> u32 {
        let n = (a >> 4 & 7) as usize;
        if n == 7 {
            return match a & 0xc {
                0 => self.dma_enable,
                4 => self.dma_irq,
                8 => 0x7ffa_c68b,
                _ => 0x00ff_fff7,
            };
        }
        match a & 0xc {
            0 => self.dma[n].base,
            4 => self.dma[n].block,
            _ => self.dma[n].control,
        }
    }

    fn write_dma(&mut self, a: u32, v: u32) {
        let n = (a >> 4 & 7) as usize;
        if n == 7 {
            match a & 0xc {
                0 => {
                    self.dma_enable = v;
                    for n in 0..7 {
                        self.start_dma(n);
                    }
                }
                4 => {
                    let flags = self.dma_irq & 0x7f00_0000 & !v;
                    self.set_dma_irq(v & 0xff_803f | flags);
                }
                _ => {}
            }
            return;
        }
        match a & 0xc {
            0 => self.dma[n].base = v & 0xff_ffff,
            4 => self.dma[n].block = v,
            _ => {
                if self.dma_done[n] != NEVER {
                    // The one before it is over in all but time.
                    self.dma_done[n] = NEVER;
                    self.finish_dma(n);
                }
                self.dma[n].control = if n == 6 { v & 0x5100_0000 | BACKWARD } else { v & 0x7177_0703 };
                if v & START == 0 {
                    self.dma[n].active = false;
                    self.dma_done[n] = NEVER;
                }
                self.start_dma(n);
            }
        }
    }

    fn set_dma_irq(&mut self, v: u32) {
        let on = v >> 15 & 1 != 0 || v >> 23 & 1 != 0 && v >> 24 & v >> 16 & 0x7f != 0;
        let before = self.dma_irq >> 31 != 0;
        self.dma_irq = v & 0x7fff_ffff | (on as u32) << 31;
        if on && !before {
            self.raise(irq::DMA);
        }
    }

    fn finish_dma(&mut self, n: usize) {
        self.dma[n].control &= !(START | TRIGGER);
        self.dma[n].active = false;
        if self.dma_irq >> (16 + n) & 1 != 0 {
            self.set_dma_irq(self.dma_irq | 1 << (24 + n));
        }
    }

    fn start_dma(&mut self, n: usize) {
        let c = self.dma[n];
        let mode = c.control >> 9 & 3;
        if c.active || c.control & START == 0 || self.dma_enable >> (n * 4 + 3) & 1 == 0 {
            return;
        }
        // Clearing a list has no device that asks for it.
        if n == 6 && c.control & TRIGGER == 0 {
            return;
        }
        let whole = |v: u32| if v == 0 { 0x1_0000 } else { v };
        let size = whole(c.block & 0xffff);
        let words = if mode == 1 { size * whole(c.block >> 16) } else { size };
        let c = &mut self.dma[n];
        c.active = true;
        c.left = words;
        c.control &= !TRIGGER;
        let c = *c;
        match n {
            0 | 1 => self.run_mdec(),
            2 => self.run_gpu_dma(),
            3 => {
                self.move_words(3, words, |bus, _| bus.cd.data_word());
                self.stall_or_end(3, words as u64 * 24);
            }
            4 => {
                self.run_spu();
                if c.control & TO_DEVICE != 0 {
                    self.move_words(4, words, |bus, v| {
                        bus.spu.dma_write(v);
                        0
                    });
                } else {
                    self.move_words(4, words, |bus, _| bus.spu.dma_read());
                }
                self.run_spu();
                self.dma_done[4] = self.now + words as u64 * 16;
            }
            6 => {
                let mut at = c.base & 0x1f_fffc;
                for i in 0..words {
                    let v = if i == words - 1 { 0xff_ffff } else { at.wrapping_sub(4) & 0x1f_ffff };
                    self.ram[at as usize / 4] = v;
                    at = at.wrapping_sub(4) & 0x1f_fffc;
                }
                self.stall_or_end(6, words as u64 + 8);
            }
            _ => self.dma_done[n] = self.now + words as u64 * 20,
        }
    }

    /// A transfer in one go keeps the processor off the bus.
    fn stall_or_end(&mut self, n: usize, cycles: u64) {
        if self.dma[n].control >> 8 & 1 == 0 {
            self.now += cycles;
            self.dma_done[n] = self.now;
        } else {
            self.dma_done[n] = self.now + cycles * 2;
        }
    }

    /// Move `words`: `with` gets the word from memory, or gives the one for it.
    fn move_words(&mut self, n: usize, words: u32, with: impl Fn(&mut Self, u32) -> u32) {
        let c = self.dma[n];
        let step = if c.control & BACKWARD != 0 { -4i32 as u32 } else { 4 };
        let mut at = c.base;
        for _ in 0..words {
            let i = (at & 0x1f_fffc) as usize / 4;
            let v = with(self, self.ram[i]);
            if c.control & TO_DEVICE == 0 {
                self.ram[i] = v;
            }
            at = at.wrapping_add(step) & 0xff_ffff;
        }
        self.dma[n].left -= words;
        if c.control >> 9 & 3 == 1 {
            self.dma[n].base = at;
            self.dma[n].block &= 0xffff;
        }
    }

    /// The drawing unit is busy with what it was just given.
    fn charge_gpu(&mut self) {
        let work = std::mem::take(&mut self.gpu.work) as u64;
        self.gpu_busy = self.gpu_busy.max(self.now) + work;
    }

    fn run_gpu_dma(&mut self) {
        self.list_at = NEVER;
        let c = self.dma[2];
        if !c.active || self.dma_done[2] != NEVER || self.gpu.dma_direction == 0 {
            return;
        }
        if self.gpu_busy > self.now {
            self.list_at = self.gpu_busy;
            return;
        }
        if c.control >> 9 & 3 != 2 {
            let words = c.left;
            if c.control & TO_DEVICE != 0 {
                self.move_words(2, words, |bus, v| {
                    bus.gpu.write(v);
                    0
                });
            } else {
                self.move_words(2, words, |bus, _| bus.gpu.read());
            }
            self.charge_gpu();
            let blocks = words.div_ceil((c.block & 0xffff).max(1));
            self.dma_done[2] = self.now + (words + blocks * 11) as u64;
            self.gpu_busy = self.gpu_busy.max(self.dma_done[2]);
            return;
        }
        // The list goes on while the drawing unit keeps up, a little at a time.
        let start = self.now;
        let mut at = c.base;
        for _ in 0..256 {
            if at & 0x80_0000 != 0 {
                self.dma[2].base = 0xff_ffff;
                self.dma_done[2] = self.now;
                self.now = start;
                return;
            }
            let i = (at & 0x1f_fffc) as usize / 4;
            let head = self.ram[i];
            let words = head >> 24;
            for k in 1..=words as usize {
                self.gpu.write(self.ram[(i + k) & (RAM_SIZE / 4 - 1)]);
            }
            at = head & 0xff_ffff;
            self.now += 6 + words as u64;
            self.charge_gpu();
            if self.gpu_busy > self.now + 64 {
                break;
            }
        }
        self.dma[2].base = at;
        self.list_at = self.now.max(self.gpu_busy).max(start + 1);
        self.now = start;
    }

    /// Codes in, pixels out, as fast as the decoder works.
    fn run_mdec(&mut self) {
        if self.mdec_at != NEVER && self.mdec_at > self.now {
            return;
        }
        self.mdec_at = NEVER;
        loop {
            let mut moved = false;
            let out = self.dma[1];
            if out.active && out.left > 0 && self.mdec.dma_out && self.mdec.has_output() {
                let mut n = 0;
                while n < out.left && self.mdec.has_output() {
                    self.move_words(1, 1, |bus, _| bus.mdec.read());
                    n += 1;
                }
                if self.dma[1].left == 0 {
                    self.dma_done[1] = self.now + n as u64;
                }
                moved = true;
            }
            let into = self.dma[0];
            if into.active && into.left > 0 && self.mdec.dma_in && self.mdec.wants_input() {
                self.move_words(0, 1, |bus, v| {
                    bus.mdec.write(v);
                    0
                });
                if self.dma[0].left == 0 {
                    self.dma_done[0] = self.now + 1;
                }
                moved = true;
            }
            // Counted from the first code of a square to its last.
            if self.mdec.work > 0 && self.mdec.has_output() {
                let work = std::mem::take(&mut self.mdec.work);
                self.mdec_at = self.now + work as u64;
                return;
            }
            if !moved {
                return;
            }
        }
    }

    // ---- memory ----------------------------------------------------------------

    /// A register, as 32 bits where it has them; `size` is 1, 2 or 4.
    fn read_io(&mut self, p: u32, size: u32) -> u32 {
        let shift = (p & 3) * 8;
        match p {
            0x1f80_1000..0x1f80_1024 => self.memory_control[(p >> 2 & 15) as usize] >> shift,
            0x1f80_1040..0x1f80_1050 => {
                let v = self.sio.read(p, self.now);
                if size == 4 && p & 15 == 8 { v | self.sio.read(p + 2, self.now) << 16 } else { v >> ((p & 1) * 8) }
            }
            0x1f80_1050..0x1f80_1060 => {
                if p & 14 == 4 { 5 } else { self.sio1[(p >> 1 & 7) as usize] as u32 }
            }
            0x1f80_1060..0x1f80_1064 => self.ram_size >> shift,
            0x1f80_1070..0x1f80_1074 => self.irq_stat >> shift,
            0x1f80_1074..0x1f80_1078 => self.irq_mask >> shift,
            0x1f80_1080..0x1f80_1100 => self.read_dma(p) >> shift,
            0x1f80_1100..0x1f80_1130 => {
                let n = (p >> 4 & 3) as usize;
                self.run_timer(n);
                self.timers[n].read(p >> 2 & 3) >> shift
            }
            0x1f80_1800..0x1f80_1804 => {
                self.now += [0, 5, 11, 0, 23][size as usize];
                let bytes = std::array::from_fn(|i| if (i as u32) < size { self.cd.read(p & 3) } else { 0 });
                u32::from_le_bytes(bytes)
            }
            0x1f80_1810..0x1f80_1814 => self.gpu.read() >> shift,
            0x1f80_1814..0x1f80_1818 => {
                let mut v = self.gpu.status();
                if self.gpu_busy > self.now {
                    v &= !(5 << 26);
                }
                v >> shift
            }
            0x1f80_1820..0x1f80_1824 => {
                let v = self.mdec.read_direct();
                self.run_mdec();
                v >> shift
            }
            0x1f80_1824..0x1f80_1828 => self.mdec.status() >> shift,
            0x1f80_1c00..0x1f80_2000 => {
                self.now += if size == 4 { 36 } else { 15 };
                self.run_spu();
                let reg = p & 0x3fe;
                let v = self.spu.read(reg) as u32;
                if size == 4 { v | (self.spu.read(reg + 2) as u32) << 16 } else { v >> ((p & 1) * 8) }
            }
            // The debug port says it can take more text.
            0x1f80_2021 => 0x0c,
            0xfffe_0130..0xfffe_0134 => self.cache_control >> shift,
            _ => NOTHING >> (32 - 8 * size),
        }
    }

    fn write_io(&mut self, p: u32, v: u32, size: u32) {
        // Registers of 32 bits see the whole bus.
        let wide = v << ((p & 3) * 8);
        match p {
            0x1f80_1000..0x1f80_1024 => self.memory_control[(p >> 2 & 15) as usize] = wide,
            0x1f80_1040..0x1f80_1050 => {
                self.sio.write(p, v, self.now);
                if size == 4 && p & 15 == 8 {
                    self.sio.write(p + 2, v >> 16, self.now);
                }
            }
            0x1f80_1050..0x1f80_1060 => self.sio1[(p >> 1 & 7) as usize] = v as u16,
            0x1f80_1060..0x1f80_1064 => self.ram_size = wide,
            0x1f80_1070..0x1f80_1074 => {
                self.irq_stat &= wide | if size == 4 { 0 } else { !(NOTHING >> (32 - 8 * size) << ((p & 3) * 8)) };
                self.set_line();
            }
            0x1f80_1074..0x1f80_1078 => {
                self.irq_mask = wide & 0x7ff;
                self.set_line();
            }
            0x1f80_1080..0x1f80_1100 => {
                // One byte of the interrupt register can be written alone.
                let v = if p & !3 == 0x1f80_10f4 && size != 4 {
                    let mask = NOTHING >> (32 - 8 * size) << ((p & 3) * 8);
                    wide & mask | self.dma_irq & !mask & 0xff_ffff
                } else {
                    wide
                };
                self.write_dma(p, v);
            }
            0x1f80_1100..0x1f80_1130 => self.write_timer(p, wide),
            0x1f80_1800..0x1f80_1804 => {
                self.now += 7;
                self.cd.write(p & 3, v as u8, self.now);
                self.cd_changed();
            }
            0x1f80_1810..0x1f80_1814 => {
                let before = self.gpu.irq;
                self.gpu.write(wide);
                self.charge_gpu();
                if self.gpu.irq && !before {
                    self.raise(irq::GPU);
                }
            }
            0x1f80_1814..0x1f80_1818 => {
                self.run_timer(0);
                self.gpu.control(wide);
                self.set_timer_rate(0);
                if wide >> 24 & 0x3f < 2 {
                    self.gpu_busy = self.now;
                }
                self.run_gpu_dma();
            }
            0x1f80_1820..0x1f80_1824 => {
                self.mdec.write(wide);
                self.run_mdec();
            }
            0x1f80_1824..0x1f80_1828 => {
                self.mdec.control(wide);
                self.run_mdec();
            }
            0x1f80_1c00..0x1f80_2000 => {
                self.run_spu();
                match size {
                    1 if p & 1 != 0 => {}
                    4 => {
                        self.spu.write(p & 0x3fe, v as u16);
                        self.spu.write((p & 0x3fe) + 2, (v >> 16) as u16);
                    }
                    _ => self.spu.write(p & 0x3fe, v as u16),
                }
                if std::mem::take(&mut self.spu.irq) {
                    self.raise(irq::SPU);
                }
            }
            0x1f80_2023 | 0x1f80_2080 => self.print(v as u8),
            0xfffe_0130 => self.cache_control = v,
            _ => return,
        }
        self.schedule();
    }

    pub fn print(&mut self, c: u8) {
        // Nobody may be reading it.
        if self.tty.len() < 1 << 20 {
            self.tty.push(c);
        }
    }

    #[cold]
    fn read_far(&mut self, a: u32, size: u32) -> u32 {
        let p = if a >= 0xc000_0000 { a } else { a & 0x1fff_ffff };
        match p {
            0x1f80_0000..0x1f80_0400 => self.scratch[(p >> 2 & 0xff) as usize] >> ((p & 3) * 8),
            0x1fc0_0000..0x1fc8_0000 => {
                self.now += [0, 7, 12, 0, 24][size as usize];
                let i = (p & 0x7ffff) as usize;
                (0..size as usize).fold(0, |v, k| v | (self.bios[i + k] as u32) << (8 * k))
            }
            0x1f00_0000..0x1f80_0000 => {
                self.now += [0, 6, 13, 0, 25][size as usize];
                NOTHING
            }
            0x1fa0_0000..0x1fc0_0000 => {
                self.now += if size == 4 { 9 } else { 5 };
                NOTHING
            }
            _ => {
                self.now += if p & !0x7f == 0x1f80_2000 { [0, 10, 25, 0, 55][size as usize] } else { 2 };
                let v = self.read_io(p, size);
                // Interrupt and DMA registers change by events alone, and
                // reading them does nothing. So does the picture chip's
                // status once its work is done.
                let status = (0x1f80_1814..0x1f80_1818).contains(&p) && self.gpu_busy <= self.now;
                if !status && !(0x1f80_1070..0x1f80_1100).contains(&p) {
                    self.effects += 1;
                    self.next = self.next.min(self.now + 1);
                }
                v
            }
        }
    }

    #[cold]
    fn write_far(&mut self, a: u32, v: u32, size: u32) {
        let p = if a >= 0xc000_0000 { a } else { a & 0x1fff_ffff };
        if p & !0x3ff == 0x1f80_0000 {
            store(&mut self.scratch[(p >> 2 & 0xff) as usize], p, v, size);
        } else {
            self.write_io(p, v, size);
        }
    }

    // For the kernel, which takes no time to look at memory.

    pub fn peek(&self, a: u32) -> u32 {
        let p = a & 0x1fff_ffff;
        match p {
            0..0x80_0000 => self.ram[(p & 0x1f_fffc) as usize / 4],
            0x1f80_0000..0x1f80_0400 => self.scratch[(p >> 2 & 0xff) as usize],
            0x1fc0_0000..0x1fc8_0000 => {
                let i = (p & 0x7_fffc) as usize;
                u32::from_le_bytes(self.bios[i..i + 4].try_into().unwrap())
            }
            _ => 0,
        }
    }

    pub fn peek8(&self, a: u32) -> u8 {
        (self.peek(a) >> ((a & 3) * 8)) as u8
    }

    pub fn peek16(&self, a: u32) -> u16 {
        (self.peek(a) >> ((a & 2) * 8)) as u16
    }

    fn poke_sized(&mut self, a: u32, v: u32, size: u32) {
        let p = a & 0x1fff_ffff;
        match p {
            0..0x80_0000 => store(&mut self.ram[(p & 0x1f_fffc) as usize / 4], p, v, size),
            0x1f80_0000..0x1f80_0400 => store(&mut self.scratch[(p >> 2 & 0xff) as usize], p, v, size),
            _ => {}
        }
    }

    pub fn poke(&mut self, a: u32, v: u32) {
        self.poke_sized(a, v, 4);
    }

    pub fn poke16(&mut self, a: u32, v: u16) {
        self.poke_sized(a, v as u32, 2);
    }

    pub fn poke8(&mut self, a: u32, v: u8) {
        self.poke_sized(a, v as u32, 1);
    }

    pub fn poke_bytes(&mut self, a: u32, bytes: &[u8]) {
        for (i, b) in bytes.iter().enumerate() {
            self.poke8(a.wrapping_add(i as u32), *b);
        }
    }

    pub fn flush_cache(&mut self) {
        self.cache.fill(NOTHING);
    }

    pub fn sync(&mut self, s: &mut Sync) {
        // The large memories first: what comes after them changes its length,
        // and must not move them between two states.
        s.field(&mut *self.ram);
        s.field(&mut *self.gpu.vram);
        s.field(&mut *self.spu.ram);
        crate::fields!(
            s, self.scratch, self.now, self.next, self.cache, self.irq_stat, self.irq_mask, self.irq_line,
            self.dma_enable, self.dma_irq, self.dma_done, self.list_at, self.mdec_at, self.gpu_busy, self.cd_line,
            self.line, self.line_part, self.line_at, self.in_hblank, self.memory_control, self.ram_size,
            self.cache_control, self.sio1,
        );
        for c in &mut self.dma {
            crate::fields!(s, c.base, c.block, c.control, c.left, c.active);
        }
        for t in &mut self.timers {
            t.sync(s);
        }
        self.gpu.sync(s);
        self.spu.sync(s);
        self.cd.sync(s);
        self.mdec.sync(s);
        self.sio.sync(s);
    }
}

impl crate::cheat::Memory for Bus {
    fn get(&self, addr: u32) -> u16 {
        self.peek16(addr)
    }
    fn put(&mut self, addr: u32, value: u16) {
        self.poke16(addr, value);
    }
    fn put_byte(&mut self, addr: u32, value: u8) {
        self.poke8(addr, value);
    }
    fn held(&self) -> u16 {
        self.sio.pads[0].input.buttons
    }
}

#[inline(always)]
fn store(word: &mut u32, a: u32, v: u32, size: u32) {
    if size == 4 {
        *word = v;
    } else {
        let shift = (a & 3) * 8;
        let mask = (NOTHING >> (32 - 8 * size)) << shift;
        *word = *word & !mask | v << shift & mask;
    }
}

/// Main memory, seen through any of its three windows.
#[inline(always)]
fn is_ram(a: u32) -> bool {
    a & 0x1f80_0000 == 0 && a < 0xc000_0000
}

/// What a word from main memory costs on top of its opcode.
const RAM_WAIT: u64 = 4;

impl cpu::Bus for Bus {
    #[inline(always)]
    fn fetch(&mut self, pc: u32) -> Option<u32> {
        let p = pc & 0x1fff_fffc;
        if self.cache[(p >> 2 & 0x3ff) as usize] == p && pc < 0xa000_0000 {
            self.now += 1;
            if p < 0x80_0000 {
                return Some(self.ram[(p & 0x1f_fffc) as usize / 4]);
            }
        } else {
            self.fill(pc);
            if is_ram(pc) {
                return Some(self.ram[(p & 0x1f_fffc) as usize / 4]);
            }
        }
        match p {
            0x1fc0_0000..0x1fc8_0000 => Some(self.peek(pc)),
            0x1f80_1080..0x1f80_1100 | 0x1f80_1c00..0x1f80_2000 => Some(self.read_io(p, 4)),
            // Nothing is there, but the bus answers.
            0x1f00_0000..0x1f80_0000 => Some(NOTHING),
            _ => None,
        }
    }

    #[inline(always)]
    fn read8(&mut self, a: u32) -> u8 {
        if is_ram(a) {
            self.now += RAM_WAIT;
            return (self.ram[(a & 0x1f_fffc) as usize / 4] >> ((a & 3) * 8)) as u8;
        }
        self.read_far(a, 1) as u8
    }

    #[inline(always)]
    fn read16(&mut self, a: u32) -> u16 {
        if is_ram(a) {
            self.now += RAM_WAIT;
            return (self.ram[(a & 0x1f_fffc) as usize / 4] >> ((a & 2) * 8)) as u16;
        }
        self.read_far(a, 2) as u16
    }

    #[inline(always)]
    fn read32(&mut self, a: u32) -> u32 {
        if is_ram(a) {
            self.now += RAM_WAIT;
            return self.ram[(a & 0x1f_fffc) as usize / 4];
        }
        self.read_far(a, 4)
    }

    #[inline(always)]
    fn write8(&mut self, a: u32, v: u32) {
        self.effects += 1;
        if is_ram(a) {
            return store(&mut self.ram[(a & 0x1f_fffc) as usize / 4], a, v, 1);
        }
        self.write_far(a, v, 1);
    }

    #[inline(always)]
    fn write16(&mut self, a: u32, v: u32) {
        self.effects += 1;
        if is_ram(a) {
            return store(&mut self.ram[(a & 0x1f_fffc) as usize / 4], a, v, 2);
        }
        self.write_far(a, v, 2);
    }

    #[inline(always)]
    fn write32(&mut self, a: u32, v: u32) {
        self.effects += 1;
        if is_ram(a) {
            self.ram[(a & 0x1f_fffc) as usize / 4] = v;
            return;
        }
        self.write_far(a, v, 4);
    }

    fn write_cache(&mut self, a: u32) {
        self.effects += 1;
        let i = (a >> 2 & 0x3fc) as usize;
        self.cache[i..i + 4].fill(NOTHING);
    }

    #[inline(always)]
    fn irq(&self) -> u32 {
        self.irq_line
    }

    #[inline(always)]
    fn effects(&self) -> u64 {
        self.effects
    }

    #[inline(always)]
    fn quiet_until(&self) -> u64 {
        self.next
    }

    #[inline(always)]
    fn clock(&self) -> u64 {
        self.now
    }

    #[inline(always)]
    fn wait_until(&mut self, clock: u64) {
        self.now = self.now.max(clock);
    }

    fn kernel_call(&mut self, cpu: &mut Cpu, op: u32) -> bool {
        self.effects += 1;
        self.kernel && kernel::call(self, cpu, op)
    }
}

impl Bus {
    /// Pay for an opcode that is not in the cache, and put its line there.
    #[cold]
    fn fill(&mut self, pc: u32) {
        let p = pc & 0x1fff_fffc;
        let ram = p < 0x80_0000;
        if pc >= 0xa000_0000 {
            self.now += if ram { 5 } else { 25 };
            return;
        }
        let words = 4 - (p >> 2 & 3);
        self.now += if ram { 4 + words as u64 } else { 25 * words as u64 };
        for k in 0..words {
            self.cache[(((p >> 2) + k) & 0x3ff) as usize] = p + k * 4;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cpu::Bus as _;

    #[test]
    fn the_movie_decoder_takes_its_time_for_every_block() {
        let mut bus = Bus::new(None);
        // One coloured square: six blocks, each a level and the end.
        for i in 0..6 {
            bus.poke(0x8001_0000 + i * 4, 0xfe00_0400);
        }
        bus.write32(0x1f80_10f0, 0x0888_8888);
        bus.write32(0x1f80_1824, 0x6000_0000);
        bus.write32(0x1f80_1820, 1 << 29 | 3 << 27 | 6);
        for (base, n, block, control) in [(0x1_0000, 0, 6, 0x0100_0201), (0x2_0000, 1, 128, 0x0100_0200)] {
            bus.write32(0x1f80_1080 + n * 16, base);
            bus.write32(0x1f80_1084 + n * 16, 1 << 16 | block);
            bus.write32(0x1f80_1088 + n * 16, control);
        }
        let start = bus.now;
        while bus.dma[1].control & START != 0 {
            assert!(bus.now < start + 100_000);
            bus.now = bus.next.max(bus.now + 1);
            bus.events();
        }
        // Games prepare for the next strip meanwhile, and count on it.
        assert!((2_688..3_000).contains(&(bus.now - start)), "{}", bus.now - start);
    }
}
