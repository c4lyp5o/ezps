//! The SPU: 24 voices of ADPCM samples with envelopes, noise, an echo unit,
//! and the CD's sound mixed in, at 44.1 kHz. It works a sample at a time, up
//! to wherever the processor is when it looks.

use std::collections::VecDeque;

use crate::state::Sync;

/// Processor cycles for each sample.
pub const CYCLES: u64 = 768;
const RAM: usize = 0x4_0000;

#[derive(Clone, Copy, PartialEq, Default, Debug)]
enum Phase {
    #[default]
    Off,
    Attack,
    Decay,
    Sustain,
    Release,
}

/// Something that moves up or down by the envelope rules.
#[derive(Clone, Copy, Default)]
struct Ramp {
    level: i32,
    counter: u32,
}

/// How a ramp moves: the seven bits of a rate, and its shape.
#[derive(Clone, Copy)]
struct Rate {
    rate: u32,
    down: bool,
    exponential: bool,
    negative: bool,
}

impl Ramp {
    fn step(&mut self, r: Rate) {
        let (shift, step) = (r.rate >> 2, 7 - (r.rate & 3) as i32);
        let step = if r.down != r.negative { !step } else { step };
        let mut step = step << 11u32.saturating_sub(shift);
        let mut count = 0x8000 >> shift.saturating_sub(11).min(31);
        if r.exponential && !r.down && self.level.abs() > 0x6000 {
            match shift {
                0..10 => step >>= 2,
                10 => {
                    step >>= 1;
                    count >>= 1;
                }
                _ => count >>= 2,
            }
        } else if r.exponential && r.down {
            step = (step * self.level.abs()) >> 15;
        }
        if r.rate & 0x7f != 0x7f {
            count = count.max(1);
        }
        self.counter += count;
        if self.counter & 0x8000 == 0 {
            return;
        }
        self.counter = 0;
        let v = self.level + step;
        self.level = if !r.down {
            v.clamp(-0x8000, 0x7fff)
        } else if r.negative {
            v.clamp(-0x8000, 0)
        } else {
            v.max(0)
        };
    }

    fn sync(&mut self, s: &mut Sync) {
        crate::fields!(s, self.level, self.counter);
    }
}

/// A volume register: a level, or a sweep.
#[derive(Clone, Copy, Default)]
struct Volume {
    reg: u16,
    ramp: Ramp,
}

impl Volume {
    fn set(&mut self, v: u16) {
        self.reg = v;
        if v & 0x8000 == 0 {
            self.ramp.level = ((v << 1) as i16) as i32;
        } else {
            self.ramp.counter = 0;
        }
    }

    #[inline(always)]
    fn step(&mut self) {
        if self.reg & 0x8000 != 0 {
            let v = self.reg as u32;
            self.ramp.step(Rate {
                rate: v & 0x7f,
                down: v >> 13 & 1 != 0,
                exponential: v >> 14 & 1 != 0,
                negative: v >> 12 & 1 != 0,
            });
        }
    }

    fn sync(&mut self, s: &mut Sync) {
        s.field(&mut self.reg);
        self.ramp.sync(s);
    }
}

#[derive(Clone, Default)]
struct Voice {
    volume: [Volume; 2],
    pitch: u16,
    start: u16,
    adsr: u32,
    repeat: u16,
    /// The game set the loop point itself: the sample's own does not count.
    repeat_set: bool,
    env: Ramp,
    phase: Phase,
    /// The block being played, in eighths of a byte address.
    at: u16,
    counter: u32,
    /// The three samples before the block, then its 28.
    samples: [i16; 31],
    /// The block has yet to be read.
    empty: bool,
    flags: u8,
    history: [i32; 2],
    /// What it plays now, before its volumes.
    out: i32,
}

impl Voice {
    fn sync(&mut self, s: &mut Sync) {
        let mut phase = self.phase as u8;
        for v in &mut self.volume {
            v.sync(s);
        }
        self.env.sync(s);
        crate::fields!(
            s, self.pitch, self.start, self.adsr, self.repeat, self.repeat_set, phase, self.at, self.counter,
            self.samples, self.empty, self.flags, self.history, self.out,
        );
        self.counter &= 0x1_ffff;
        self.phase = [Phase::Off, Phase::Attack, Phase::Decay, Phase::Sustain, Phase::Release][phase as usize % 5];
    }

    fn envelope(&mut self) {
        let a = self.adsr;
        let rate = match self.phase {
            Phase::Off => return,
            Phase::Attack => Rate { rate: a >> 8 & 0x7f, down: false, exponential: a >> 15 & 1 != 0, negative: false },
            Phase::Decay => Rate { rate: (a >> 4 & 15) << 2, down: true, exponential: true, negative: false },
            Phase::Sustain => {
                Rate { rate: a >> 22 & 0x7f, down: a >> 30 & 1 != 0, exponential: a >> 31 != 0, negative: false }
            }
            Phase::Release => {
                Rate { rate: (a >> 16 & 31) << 2, down: true, exponential: a >> 21 & 1 != 0, negative: false }
            }
        };
        self.env.step(rate);
        match self.phase {
            Phase::Attack if self.env.level >= 0x7fff => self.phase = Phase::Decay,
            Phase::Decay if self.env.level <= ((a & 15) as i32 + 1) * 0x800 => self.phase = Phase::Sustain,
            Phase::Release if self.env.level == 0 => self.phase = Phase::Off,
            _ => {}
        }
    }
}

pub struct Spu {
    pub ram: Box<[u16; RAM]>,
    voices: [Voice; 24],
    master: [Volume; 2],
    echo_volume: [i16; 2],
    cd_volume: [i16; 2],
    ext_volume: [i16; 2],
    pitch_mod: u32,
    noise_on: u32,
    echo_on: u32,
    ended: u32,
    key_on: u32,
    key_off: u32,
    keys: [u32; 2],
    control: u16,
    ram_control: u16,
    irq_at: u16,
    irq_flag: bool,
    /// The interrupt line went up since the bus last looked.
    pub irq: bool,
    transfer: u16,
    transfer_at: u32,
    fifo: VecDeque<u16>,
    noise: i16,
    noise_timer: i32,
    capture_at: u32,

    echo_base: u16,
    echo_at: u32,
    echo: [u16; 32],
    echo_in: [[i16; 64]; 2],
    echo_out: [[i16; 64]; 2],
    echo_n: usize,

    /// The next sample is made when the clock gets here.
    next: u64,
    pub out: Vec<i16>,
    /// Keep what is made. Off, the chip runs but nothing is stored.
    pub capture: bool,
}

impl Default for Spu {
    fn default() -> Self {
        Self::new()
    }
}

fn limit(v: i32) -> i32 {
    v.clamp(-0x8000, 0x7fff)
}

impl Spu {
    pub fn new() -> Self {
        Self {
            ram: vec![0u16; RAM].into_boxed_slice().try_into().unwrap(),
            voices: std::array::from_fn(|_| Voice { empty: true, ..Voice::default() }),
            master: Default::default(),
            echo_volume: [0; 2],
            cd_volume: [0; 2],
            ext_volume: [0; 2],
            pitch_mod: 0,
            noise_on: 0,
            echo_on: 0,
            ended: 0,
            key_on: 0,
            key_off: 0,
            keys: [0; 2],
            control: 0,
            ram_control: 4,
            irq_at: 0,
            irq_flag: false,
            irq: false,
            transfer: 0,
            transfer_at: 0,
            fifo: VecDeque::new(),
            noise: 1,
            noise_timer: 0,
            capture_at: 0,
            echo_base: 0,
            echo_at: 0,
            echo: [0; 32],
            echo_in: [[0; 64]; 2],
            echo_out: [[0; 64]; 2],
            echo_n: 0,
            next: CYCLES,
            out: Vec::new(),
            capture: true,
        }
    }

    /// When the bus should look again: often when an interrupt may come.
    pub fn next(&self) -> u64 {
        if self.control & 0x8040 == 0x8040 { self.next } else { self.next + 31 * CYCLES }
    }

    /// Make every sample up to `now`.
    pub fn run(&mut self, now: u64, cd: &mut VecDeque<(i16, i16)>) {
        while self.next <= now {
            self.next += CYCLES;
            self.sample(cd);
        }
    }

    // ---- registers -----------------------------------------------------------

    /// Read the register at `a`, an offset from 1F801C00h.
    pub fn read(&self, a: u32) -> u16 {
        let half = |v: u32| if a & 2 == 0 { v as u16 } else { (v >> 16) as u16 };
        match a {
            0..0x180 => {
                let v = &self.voices[a as usize >> 4];
                match a & 15 {
                    0 => v.volume[0].reg,
                    2 => v.volume[1].reg,
                    4 => v.pitch,
                    6 => v.start,
                    8 => v.adsr as u16,
                    10 => (v.adsr >> 16) as u16,
                    12 => v.env.level as u16,
                    _ => v.repeat,
                }
            }
            0x180 | 0x182 => self.master[a as usize >> 1 & 1].reg,
            0x184 | 0x186 => self.echo_volume[a as usize >> 1 & 1] as u16,
            0x188 | 0x18a => half(self.keys[0]),
            0x18c | 0x18e => half(self.keys[1]),
            0x190 | 0x192 => half(self.pitch_mod),
            0x194 | 0x196 => half(self.noise_on),
            0x198 | 0x19a => half(self.echo_on),
            0x19c | 0x19e => half(self.ended),
            0x1a2 => self.echo_base,
            0x1a4 => self.irq_at,
            0x1a6 => self.transfer,
            0x1aa => self.control,
            0x1ac => self.ram_control,
            0x1ae => {
                let mode = self.control >> 4 & 3;
                self.control & 0x3f
                    | (self.irq_flag as u16) << 6
                    | (mode >> 1) << 7
                    | ((mode == 2) as u16) << 8
                    | ((mode == 3) as u16) << 9
                    | ((self.capture_at >= 0x100) as u16) << 11
            }
            0x1b0 | 0x1b2 => self.cd_volume[a as usize >> 1 & 1] as u16,
            0x1b4 | 0x1b6 => self.ext_volume[a as usize >> 1 & 1] as u16,
            0x1b8 | 0x1ba => self.master[a as usize >> 1 & 1].ramp.level as u16,
            0x1c0..0x200 => self.echo[(a as usize - 0x1c0) / 2],
            0x200..0x260 => self.voices[(a as usize - 0x200) / 4].volume[a as usize >> 1 & 1].ramp.level as u16,
            _ => 0,
        }
    }

    pub fn write(&mut self, a: u32, v: u16) {
        let half = |old: &mut u32| {
            *old = if a & 2 == 0 { *old & 0xffff_0000 | v as u32 } else { *old & 0xffff | (v as u32 & 0xff) << 16 }
        };
        match a {
            0..0x180 => {
                let voice = &mut self.voices[a as usize >> 4];
                match a & 15 {
                    0 => voice.volume[0].set(v),
                    2 => voice.volume[1].set(v),
                    4 => voice.pitch = v,
                    6 => voice.start = v,
                    8 => voice.adsr = voice.adsr & 0xffff_0000 | v as u32,
                    10 => voice.adsr = voice.adsr & 0xffff | (v as u32) << 16,
                    12 => voice.env.level = v as i16 as i32,
                    _ => {
                        voice.repeat = v;
                        voice.repeat_set = true;
                    }
                }
            }
            0x180 | 0x182 => self.master[a as usize >> 1 & 1].set(v),
            0x184 | 0x186 => self.echo_volume[a as usize >> 1 & 1] = v as i16,
            0x188 | 0x18a => {
                half(&mut self.keys[0]);
                self.key_on |= if a & 2 == 0 { v as u32 } else { (v as u32 & 0xff) << 16 };
            }
            0x18c | 0x18e => {
                half(&mut self.keys[1]);
                self.key_off |= if a & 2 == 0 { v as u32 } else { (v as u32 & 0xff) << 16 };
            }
            0x190 | 0x192 => half(&mut self.pitch_mod),
            0x194 | 0x196 => half(&mut self.noise_on),
            0x198 | 0x19a => half(&mut self.echo_on),
            0x1a2 => {
                self.echo_base = v;
                self.echo_at = v as u32 * 4;
            }
            0x1a4 => {
                self.irq_at = v;
            }
            0x1a6 => {
                self.transfer = v;
                self.transfer_at = v as u32 * 4;
            }
            0x1a8 => {
                if self.fifo.len() < 32 {
                    self.fifo.push_back(v);
                }
                if self.control >> 4 & 3 == 1 {
                    self.empty_fifo();
                }
            }
            0x1aa => {
                self.control = v;
                if v & 0x40 == 0 {
                    self.irq_flag = false;
                }
                if v >> 4 & 3 == 1 {
                    self.empty_fifo();
                }
            }
            0x1ac => self.ram_control = v,
            0x1b0 | 0x1b2 => self.cd_volume[a as usize >> 1 & 1] = v as i16,
            0x1b4 | 0x1b6 => self.ext_volume[a as usize >> 1 & 1] = v as i16,
            0x1c0..0x200 => self.echo[(a as usize - 0x1c0) / 2] = v,
            _ => {}
        }
    }

    // ---- its memory --------------------------------------------------------

    fn empty_fifo(&mut self) {
        while let Some(v) = self.fifo.pop_front() {
            self.store(v);
        }
    }

    fn store(&mut self, v: u16) {
        self.touch(self.transfer_at);
        self.ram[self.transfer_at as usize & (RAM - 1)] = v;
        self.transfer_at = (self.transfer_at + 1) & (RAM as u32 - 1);
    }

    pub fn dma_write(&mut self, v: u32) {
        self.store(v as u16);
        self.store((v >> 16) as u16);
    }

    pub fn dma_read(&mut self) -> u32 {
        let mut half = || {
            self.touch(self.transfer_at);
            let v = self.ram[self.transfer_at as usize & (RAM - 1)];
            self.transfer_at = (self.transfer_at + 1) & (RAM as u32 - 1);
            v as u32
        };
        half() | half() << 16
    }

    /// Something uses the halfword `at`: the interrupt may be set on it.
    #[inline(always)]
    fn touch(&mut self, at: u32) {
        if at >> 2 == self.irq_at as u32 && self.control & 0x8040 == 0x8040 && !self.irq_flag {
            self.irq_flag = true;
            self.irq = true;
        }
    }

    // ---- making sound --------------------------------------------------------

    /// Read the next block of voice `n`.
    fn read_block(&mut self, n: usize) {
        let at = self.voices[n].at as u32 * 4;
        self.touch(at);
        self.touch(at + 4);
        let words: [u16; 8] = std::array::from_fn(|i| self.ram[(at as usize + i) & (RAM - 1)]);
        let v = &mut self.voices[n];
        v.empty = false;
        v.flags = (words[0] >> 8) as u8;
        if v.flags & 4 != 0 && !v.repeat_set {
            v.repeat = v.at;
        }
        let shift = if words[0] & 15 > 12 { 9 } else { words[0] & 15 };
        let filter = (words[0] >> 4 & 7).min(4) as usize;
        let (k0, k1) = ([0, 60, 115, 98, 122][filter], [0, 0, -52, -55, -60][filter]);
        v.samples.copy_within(28.., 0);
        for i in 0..28 {
            let nibble = words[1 + i / 4] >> (i % 4 * 4);
            let s = ((nibble << 12) as i16 as i32) >> shift;
            let s = limit(s + ((v.history[0] * k0 + v.history[1] * k1 + 32) >> 6));
            v.history = [s, v.history[0]];
            v.samples[3 + i] = s as i16;
        }
    }

    fn start(&mut self, n: usize) {
        let v = &mut self.voices[n];
        v.at = v.start & !1;
        v.counter = 0;
        v.history = [0; 2];
        v.samples = [0; 31];
        v.empty = true;
        v.repeat_set = false;
        v.env = Ramp::default();
        v.phase = Phase::Attack;
        self.ended &= !(1 << n);
    }

    fn step_noise(&mut self) {
        let (shift, step) = (self.control >> 10 & 15, self.control >> 8 & 3);
        self.noise_timer -= 4 + step as i32;
        if self.noise_timer < 0 {
            let v = self.noise as u16;
            let bit = (v >> 15 ^ v >> 12 ^ v >> 11 ^ v >> 10 ^ 1) & 1;
            self.noise = (v << 1 | bit) as i16;
            let more = 0x2_0000 >> shift;
            self.noise_timer += more;
            if self.noise_timer < 0 {
                self.noise_timer += more;
            }
        }
    }

    /// Voice `n` for one sample: what it adds, before its volumes.
    fn voice(&mut self, n: usize, before: i32) {
        if self.voices[n].empty {
            self.read_block(n);
        }
        let noise = self.noise as i32;
        let modulated = n > 0 && self.pitch_mod >> n & 1 != 0;
        let v = &mut self.voices[n];
        if v.phase == Phase::Off {
            v.out = 0;
        } else {
            let sample = if self.noise_on >> n & 1 != 0 {
                noise
            } else {
                let at = (v.counter >> 12) as usize;
                let i = (v.counter >> 4 & 0xff) as usize;
                let s: &[i16; 4] = v.samples[at..at + 4].try_into().unwrap();
                ((GAUSS[0xff - i] as i32 * s[0] as i32) >> 15)
                    + ((GAUSS[0x1ff - i] as i32 * s[1] as i32) >> 15)
                    + ((GAUSS[0x100 + i] as i32 * s[2] as i32) >> 15)
                    + ((GAUSS[i] as i32 * s[3] as i32) >> 15)
            };
            v.out = (sample * v.env.level) >> 15;
            v.envelope();
        }
        for volume in &mut v.volume {
            volume.step();
        }
        let mut step = v.pitch as i32;
        if modulated {
            step = ((step as i16 as i32 * (before + 0x8000)) >> 15) & 0xffff;
        }
        v.counter += step.min(0x4000) as u32;
        if v.counter >> 12 >= 28 {
            v.counter -= 28 << 12;
            v.empty = true;
            v.at = v.at.wrapping_add(2);
            if v.flags & 1 != 0 {
                v.at = v.repeat & !1;
                self.ended |= 1 << n;
                if v.flags & 2 == 0 && self.noise_on >> n & 1 == 0 {
                    v.phase = Phase::Off;
                    v.env.level = 0;
                }
            }
        }
    }

    fn sample(&mut self, cd: &mut VecDeque<(i16, i16)>) {
        let (on, off) = (std::mem::take(&mut self.key_on), std::mem::take(&mut self.key_off));
        if on | off != 0 {
            for n in 0..24 {
                if off >> n & 1 != 0 && self.voices[n].phase != Phase::Off {
                    self.voices[n].phase = Phase::Release;
                    self.voices[n].env.counter = 0;
                }
                if on >> n & 1 != 0 {
                    self.start(n);
                }
            }
        }
        self.step_noise();
        let mut dry = [0i32; 2];
        let mut wet = [0i32; 2];
        let mut before = 0;
        for n in 0..24 {
            self.voice(n, before);
            let v = &self.voices[n];
            before = v.out;
            if v.out != 0 {
                for side in 0..2 {
                    let s = (v.out * v.volume[side].ramp.level) >> 15;
                    dry[side] += s;
                    if self.echo_on >> n & 1 != 0 {
                        wet[side] += s;
                    }
                }
            }
        }
        let (l, r) = cd.pop_front().unwrap_or((0, 0));
        self.record(l, r);
        if self.control & 1 != 0 {
            for (side, s) in [l, r].into_iter().enumerate() {
                let s = (s as i32 * self.cd_volume[side] as i32) >> 15;
                dry[side] += s;
                if self.control & 4 != 0 {
                    wet[side] += s;
                }
            }
        }
        // Without its unmute bit the voices are silent; the CD is not.
        let echo = self.run_echo(wet.map(limit));
        for volume in &mut self.master {
            volume.step();
        }
        if self.capture {
            for side in 0..2 {
                let s = limit(dry[side] + ((echo[side] * self.echo_volume[side] as i32) >> 15));
                let s = if self.control & 0x4000 != 0 { s } else { 0 };
                self.out.push(((s * self.master[side].ramp.level) >> 15) as i16);
            }
        }
    }

    /// The chip writes the CD's sound and two of its voices into its memory.
    fn record(&mut self, l: i16, r: i16) {
        let at = self.capture_at;
        for (i, v) in [l, r, self.voices[1].out as i16, self.voices[3].out as i16].into_iter().enumerate() {
            let at = i as u32 * 0x200 + at;
            if self.ram_control & 12 != 0 {
                self.touch(at);
            }
            self.ram[at as usize] = v as u16;
        }
        self.capture_at = (at + 1) & 0x1ff;
    }

    // ---- echo ----------------------------------------------------------------

    fn echo_place(&self, offset: i32) -> usize {
        let base = self.echo_base as i32 * 4;
        let size = RAM as i32 - base;
        (base + (self.echo_at as i32 - base + offset).rem_euclid(size)) as usize
    }

    /// A halfword of the echo's memory, `reg` being its register.
    fn echo_read(&mut self, reg: usize, more: i32) -> i32 {
        let at = self.echo_place(self.echo[reg] as i32 * 4 + more);
        self.touch(at as u32);
        self.ram[at] as i16 as i32
    }

    fn echo_write(&mut self, reg: usize, v: i32) {
        if self.control & 0x80 != 0 {
            let at = self.echo_place(self.echo[reg] as i32 * 4);
            self.touch(at as u32);
            self.ram[at] = limit(v) as u16;
        }
    }

    /// The echo works at half the rate, one side at a time, between filters.
    fn run_echo(&mut self, input: [i32; 2]) -> [i32; 2] {
        let n = self.echo_n;
        for side in 0..2 {
            self.echo_in[side][n & 63] = input[side] as i16;
        }
        let side = n & 1;
        let filter = |ring: &[i16; 64]| {
            // Every second one but the middle is zero.
            let at = |back: usize| ring[(n + 64 - back) & 63] as i32;
            let sum: i32 = FILTER.iter().enumerate().map(|(i, k)| k * (at(i * 2) + at(38 - i * 2))).sum();
            (sum + 0x4000 * at(19)) >> 15
        };
        let v = limit(filter(&self.echo_in[side]));
        let v = self.echo_side(side, v);
        self.echo_out[side][n & 63] = v as i16;
        self.echo_out[side ^ 1][n & 63] = 0;
        if side == 1 {
            self.echo_at += 1;
            if self.echo_at as usize >= RAM {
                self.echo_at = self.echo_base as u32 * 4;
            }
        }
        self.echo_n = (n + 1) & 63;
        std::array::from_fn(|side| limit(filter(&self.echo_out[side]) * 2))
    }

    fn echo_side(&mut self, side: usize, input: i32) -> i32 {
        let k = |s: &Self, reg: usize| s.echo[reg] as i16 as i32;
        let input = (input * k(self, 30 + side)) >> 15;
        let wall = k(self, 7);
        let iir = k(self, 2);
        // Same side, then from the other one.
        for (dst, src) in [(10 + side, 16 + side), (18 + side, 24 + (side ^ 1))] {
            let old = self.echo_read(dst, -1);
            let v = input + ((self.echo_read(src, 0) * wall) >> 15) - old;
            self.echo_write(dst, ((limit(v) * iir) >> 15) + old);
        }
        let mut out = 0;
        for (volume, reg) in [(3, 12), (4, 14), (5, 20), (6, 22)] {
            out += (k(self, volume) * self.echo_read(reg + side, 0)) >> 15;
        }
        let mut out = limit(out);
        for (volume, disp, reg) in [(8, 0, 26), (9, 1, 28)] {
            let g = k(self, volume);
            let back = -(self.echo[disp] as i32 * 4);
            let old = self.echo_read(reg + side, back);
            out = limit(out - ((g * old) >> 15));
            self.echo_write(reg + side, out);
            out = limit(((out * g) >> 15) + old);
        }
        out
    }

    pub fn sync(&mut self, s: &mut Sync) {
        for v in &mut self.voices {
            v.sync(s);
        }
        for v in &mut self.master {
            v.sync(s);
        }
        crate::fields!(
            s, self.echo_volume, self.cd_volume, self.ext_volume, self.pitch_mod, self.noise_on, self.echo_on,
            self.ended, self.key_on, self.key_off, self.keys, self.control, self.ram_control, self.irq_at,
            self.irq_flag, self.irq, self.transfer, self.transfer_at, self.fifo, self.noise, self.noise_timer,
            self.capture_at, self.echo_base, self.echo_at, self.echo, self.echo_in, self.echo_out, self.echo_n,
            self.next,
        );
        self.capture_at &= 0x1ff;
    }
}

/// The first half of the echo's filter, its zeros left out.
const FILTER: [i32; 10] = [-1, 2, -10, 35, -103, 266, -616, 1332, -2960, 10246];

/// The weights between samples, from psx-spx.
#[rustfmt::skip]
const GAUSS: [i16; 512] = [
    -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1,
    0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 3, 3,
    3, 4, 4, 5, 5, 6, 7, 7, 8, 9, 9, 10, 11, 12, 13, 14,
    15, 16, 17, 18, 19, 21, 22, 24, 25, 27, 28, 30, 32, 33, 35, 37,
    39, 41, 44, 46, 48, 51, 53, 56, 58, 61, 64, 67, 70, 73, 77, 80,
    84, 87, 91, 95, 99, 103, 107, 111, 116, 120, 125, 130, 135, 140, 145, 150,
    156, 161, 167, 173, 179, 186, 192, 199, 205, 212, 219, 227, 234, 242, 250, 257,
    266, 274, 283, 291, 300, 309, 319, 328, 338, 348, 358, 369, 379, 390, 401, 412,
    424, 436, 448, 460, 473, 485, 498, 512, 525, 539, 553, 567, 582, 597, 612, 627,
    643, 659, 675, 692, 708, 726, 743, 761, 779, 797, 816, 835, 854, 874, 894, 914,
    935, 956, 977, 999, 1020, 1043, 1066, 1089, 1112, 1136, 1160, 1184, 1209, 1234, 1260, 1286,
    1312, 1339, 1366, 1394, 1422, 1450, 1479, 1508, 1537, 1567, 1598, 1628, 1660, 1691, 1723, 1756,
    1789, 1822, 1856, 1890, 1924, 1959, 1995, 2031, 2067, 2104, 2141, 2179, 2217, 2256, 2295, 2334,
    2374, 2415, 2456, 2497, 2539, 2582, 2624, 2668, 2712, 2756, 2801, 2846, 2892, 2938, 2985, 3032,
    3079, 3128, 3176, 3225, 3275, 3325, 3376, 3427, 3479, 3531, 3584, 3637, 3691, 3745, 3799, 3855,
    3910, 3967, 4023, 4081, 4138, 4197, 4255, 4315, 4374, 4435, 4495, 4557, 4619, 4681, 4744, 4807,
    4871, 4935, 5000, 5065, 5131, 5197, 5264, 5332, 5399, 5468, 5536, 5606, 5676, 5746, 5817, 5888,
    5959, 6032, 6104, 6177, 6251, 6325, 6400, 6475, 6550, 6626, 6702, 6779, 6856, 6934, 7012, 7091,
    7170, 7249, 7329, 7409, 7490, 7571, 7653, 7735, 7817, 7900, 7983, 8066, 8150, 8234, 8319, 8404,
    8489, 8575, 8661, 8748, 8834, 8922, 9009, 9097, 9185, 9273, 9362, 9451, 9541, 9630, 9720, 9811,
    9901, 9992, 10083, 10174, 10266, 10358, 10450, 10542, 10635, 10727, 10820, 10913, 11007, 11100, 11194, 11288,
    11382, 11476, 11571, 11665, 11760, 11855, 11950, 12045, 12140, 12236, 12331, 12427, 12522, 12618, 12714, 12809,
    12905, 13001, 13097, 13193, 13289, 13385, 13481, 13577, 13673, 13769, 13865, 13961, 14056, 14152, 14248, 14343,
    14439, 14534, 14630, 14725, 14820, 14915, 15010, 15104, 15199, 15293, 15387, 15481, 15575, 15669, 15762, 15855,
    15948, 16041, 16133, 16226, 16317, 16409, 16500, 16592, 16682, 16773, 16863, 16953, 17042, 17131, 17220, 17308,
    17396, 17484, 17571, 17658, 17744, 17830, 17916, 18001, 18086, 18170, 18254, 18337, 18420, 18502, 18584, 18665,
    18746, 18826, 18905, 18985, 19063, 19141, 19219, 19295, 19372, 19447, 19522, 19597, 19671, 19744, 19816, 19888,
    19959, 20030, 20100, 20169, 20238, 20306, 20373, 20439, 20505, 20570, 20634, 20698, 20760, 20822, 20884, 20944,
    21004, 21063, 21121, 21178, 21235, 21290, 21345, 21399, 21452, 21505, 21556, 21607, 21657, 21706, 21754, 21801,
    21848, 21893, 21938, 21982, 22025, 22066, 22107, 22148, 22187, 22225, 22262, 22299, 22334, 22369, 22402, 22435,
    22467, 22498, 22527, 22556, 22584, 22611, 22637, 22662, 22686, 22709, 22731, 22752, 22772, 22791, 22809, 22826,
    22842, 22857, 22872, 22885, 22897, 22908, 22918, 22927, 22935, 22942, 22948, 22953, 22957, 22960, 22962, 22963,
];

#[cfg(test)]
mod tests {
    use super::*;

    /// An SPU with a loud square wave at 1000h, looping, on voice 0.
    fn playing() -> Spu {
        let mut spu = Spu::new();
        spu.write(0x1aa, 0xc000);
        spu.write(0x1a6, 0x200);
        for w in [0x0600u16, 0x7777, 0x7777, 0x7777, 0x7999, 0x9999, 0x9999, 0x9999, 0x0300, 0, 0, 0, 0, 0, 0, 0] {
            spu.write(0x1a8, w);
        }
        spu.write(0x1aa, 0xc010);
        spu.write(0x180, 0x3fff);
        spu.write(0x182, 0x3fff);
        spu.write(0x00, 0x3fff);
        spu.write(0x04, 0x1000);
        spu.write(0x06, 0x200);
        spu.write(0x08, 0x000f);
        spu.write(0x188, 1);
        spu
    }

    #[test]
    fn a_voice_is_heard_on_its_side_and_ends_when_told() {
        let mut spu = playing();
        spu.run(200 * CYCLES, &mut VecDeque::new());
        assert_eq!(spu.out.len(), 400);
        assert!(spu.out.iter().step_by(2).any(|&v| v > 0x3000));
        assert!(spu.out.iter().skip(1).step_by(2).all(|&v| v == 0));
        assert_eq!(spu.read(0x19c), 1, "it reached the end and went back");
        spu.write(0x18c, 1);
        spu.run(400 * CYCLES, &mut VecDeque::new());
        assert_eq!(spu.read(0x0c), 0);
    }

    #[test]
    fn the_interrupt_comes_when_the_voice_gets_there() {
        let mut spu = playing();
        spu.write(0x1a4, 0x202);
        spu.write(0x1aa, 0xc050);
        spu.run(20 * CYCLES, &mut VecDeque::new());
        assert!(!spu.irq);
        spu.run(40 * CYCLES, &mut VecDeque::new());
        assert!(spu.irq && spu.read(0x1ae) & 0x40 != 0);
    }

    #[test]
    fn the_cd_is_mixed_in() {
        let mut spu = Spu::new();
        spu.write(0x1aa, 0xc001);
        spu.write(0x180, 0x3fff);
        spu.write(0x1b0, 0x7fff);
        let mut cd = VecDeque::from([(1000, 1000); 4]);
        spu.run(4 * CYCLES, &mut cd);
        assert!(cd.is_empty());
        assert_eq!(spu.out[6..], [998, 0]);
    }

    /// Silence in, silence out; and an echo comes later than its sound, with
    /// the "room" settings that games use.
    #[test]
    fn an_echo_comes_back_and_dies_out() {
        let mut spu = playing();
        let room = [
            0x7d, 0x5b, 0x6d80, 0x54b8, 0xbed0, 0, 0, 0xba80, 0x5800, 0x5300, 0x4d6, 0x333, 0x3f0, 0x227, 0x374, 0x1ef,
            0x334, 0x1b5, 0, 0, 0, 0, 0, 0, 0, 0, 0x1b4, 0x136, 0xb8, 0x5c, 0x8000, 0x8000,
        ];
        spu.write(0x1a2, 0xfb28);
        for (i, v) in room.into_iter().enumerate() {
            spu.write(0x1c0 + i as u32 * 2, v);
        }
        spu.write(0x184, 0x3fff);
        spu.write(0x186, 0x3fff);
        spu.write(0x198, 1);
        spu.write(0x1aa, 0xc080);
        spu.run(300 * CYCLES, &mut VecDeque::new());
        spu.write(0x18c, 1);
        spu.run(1000 * CYCLES, &mut VecDeque::new());
        spu.out.clear();
        spu.run(6000 * CYCLES, &mut VecDeque::new());
        assert!(spu.out.iter().any(|v| v.abs() > 100), "no echo");
        spu.run(200_000 * CYCLES, &mut VecDeque::new());
        assert!(spu.out[spu.out.len() - 1000..].iter().all(|v| v.abs() < 20), "it never dies");
    }
}
