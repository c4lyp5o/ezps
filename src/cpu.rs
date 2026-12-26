//! The R3000A: a MIPS I processor with a branch delay slot, a load delay slot
//! and no memory protection. It sees the console through [`Bus`].

use crate::gte::Gte;
use crate::state::Sync;

/// What the processor is wired to. Stores pass the whole register: the
/// hardware puts all 32 bits on the bus, and some registers take them.
pub trait Bus: Sized {
    /// The opcode at `pc`, or `None` where nothing answers.
    fn fetch(&mut self, pc: u32) -> Option<u32>;
    fn read8(&mut self, a: u32) -> u8;
    fn read16(&mut self, a: u32) -> u16;
    fn read32(&mut self, a: u32) -> u32;
    fn write8(&mut self, a: u32, v: u32);
    fn write16(&mut self, a: u32, v: u32);
    fn write32(&mut self, a: u32, v: u32);
    /// A store while the cache is isolated: it reaches the cache only.
    fn write_cache(&mut self, _a: u32) {}
    /// Bit 10 of CAUSE when an interrupt is waiting, else 0.
    fn irq(&self) -> u32 {
        0
    }
    /// Grows whenever something outside the processor may have changed, or
    /// was read that changes by itself.
    fn effects(&self) -> u64 {
        0
    }
    /// Until when nothing changes but by the processor.
    fn quiet_until(&self) -> u64 {
        0
    }
    fn clock(&self) -> u64 {
        0
    }
    /// The processor waits until `clock`.
    fn wait_until(&mut self, _clock: u64) {}
    /// An opcode from the built-in kernel. False when this is not one.
    fn kernel_call(&mut self, _cpu: &mut Cpu, _op: u32) -> bool {
        false
    }
}

/// Exception codes, as CAUSE holds them.
pub mod exception {
    pub const INTERRUPT: u32 = 0;
    pub const LOAD_ADDRESS: u32 = 4;
    pub const STORE_ADDRESS: u32 = 5;
    pub const FETCH_BUS: u32 = 6;
    pub const SYSCALL: u32 = 8;
    pub const BREAK: u32 = 9;
    pub const RESERVED: u32 = 10;
    pub const COPROCESSOR: u32 = 11;
    pub const OVERFLOW: u32 = 12;
}
use exception::*;

const ISOLATE_CACHE: u32 = 1 << 16;

#[derive(Clone)]
pub struct Cpu {
    pub r: [u32; 32],
    pub hi: u32,
    pub lo: u32,
    /// The next opcode to run, and the one after it.
    pub pc: u32,
    pub next: u32,
    /// The register a load will fill after the next opcode, 0 for none.
    pub load_reg: u32,
    pub load_value: u32,
    /// The next opcode is in a branch's delay slot, and whether that branch
    /// is taken.
    pub slot: bool,
    pub taken: bool,
    pub sr: u32,
    pub cause: u32,
    pub epc: u32,
    pub bad: u32,
    pub tar: u32,
    /// BPC, BDA, DCIC, BDAM, BPCM: kept, but nothing acts on them.
    debug: [u32; 5],
    pub gte: Gte,
    hilo_at: u64,
    gte_at: u64,
    idle: Idle,
}

/// The last short loop, to notice when it only waits. Not part of a state.
#[derive(Clone, Default)]
struct Idle {
    pc: u32,
    r: [u32; 32],
    effects: u64,
    at: u64,
    cycles: u64,
}

impl Default for Cpu {
    fn default() -> Self {
        Self::new()
    }
}

impl Cpu {
    pub fn new() -> Self {
        Self {
            r: [0; 32],
            hi: 0,
            lo: 0,
            pc: 0xbfc0_0000,
            next: 0xbfc0_0004,
            load_reg: 0,
            load_value: 0,
            slot: false,
            taken: false,
            sr: 0x1040_0000,
            cause: 0,
            epc: 0,
            bad: 0,
            tar: 0,
            debug: [0; 5],
            gte: Gte::default(),
            hilo_at: 0,
            gte_at: 0,
            idle: Idle::default(),
        }
    }

    /// Go on at `pc`, with nothing left over from before.
    pub fn jump(&mut self, pc: u32) {
        self.pc = pc;
        self.next = pc.wrapping_add(4);
        self.slot = false;
        self.taken = false;
        self.finish_load();
    }

    /// A load that is on its way arrives now.
    pub fn finish_load(&mut self) {
        self.r[self.load_reg as usize & 31] = self.load_value;
        self.r[0] = 0;
        self.load_reg = 0;
    }

    /// `code` happened at the opcode at `pc`.
    fn raise(&mut self, code: u32, pc: u32, slot: bool, taken: bool, unit: u32) {
        self.finish_load();
        self.idle.pc = 0;
        self.cause = self.cause & 0x300 | code << 2 | unit << 28;
        self.epc = pc;
        if slot {
            self.epc = pc.wrapping_sub(4);
            self.cause |= 1 << 31 | (taken as u32) << 30;
            self.tar = self.pc;
        }
        self.sr = self.sr & !0x3f | self.sr << 2 & 0x3c;
        let vector = if self.sr & 1 << 22 != 0 { 0xbfc0_0180 } else { 0x8000_0080 };
        self.jump(vector);
    }

    /// `rfe`: back to the state from before the exception.
    pub fn leave_exception(&mut self) {
        self.sr = self.sr & !0xf | self.sr >> 2 & 0xf;
    }

    #[inline(always)]
    fn set(&mut self, reg: u32, value: u32) {
        self.r[reg as usize & 31] = value;
        self.r[0] = 0;
    }

    /// A short loop starts again. When a whole turn changed nothing, every
    /// turn until the next event is the same: take them all at once. The
    /// clock ends up where it would have.
    fn turn<B: Bus>(&mut self, bus: &mut B) {
        let (now, effects) = (bus.clock(), bus.effects());
        let i = &mut self.idle;
        // After a state was loaded `at` may be ahead, but then `pc` is 0.
        let cycles = now.wrapping_sub(i.at);
        if i.pc != self.pc || i.effects != effects || i.r != self.r || i.cycles != cycles {
            if i.effects == effects {
                i.cycles = if i.pc == self.pc { cycles } else { 0 };
                i.r = self.r;
            } else {
                // Copying the registers can wait until the rest is steady.
                i.cycles = 0;
            }
            (i.pc, i.effects, i.at) = (self.pc, effects, now);
            return;
        }
        let skip = bus.quiet_until().saturating_sub(now) / cycles.max(1) * cycles;
        i.at = now + skip;
        for at in [&mut self.hilo_at, &mut self.gte_at] {
            if *at > now {
                *at += skip;
            }
        }
        bus.wait_until(now + skip);
    }

    #[inline(always)]
    fn branch<B: Bus>(&mut self, bus: &mut B, taken: bool, op: u32) {
        // From the delay slot, wherever a branch before this one put that.
        self.slot = true;
        self.taken = taken;
        if taken {
            self.next = self.pc.wrapping_add((op as i16 as i32 as u32) << 2);
            // Back by sixteen opcodes at most.
            if op & 0xffff >= 0xfff0 {
                self.turn(bus);
            }
        }
    }

    /// Fill `reg` one opcode from now. `before` is what the register held
    /// when this opcode started: a load straight after another to the same
    /// register wins, and the first is never seen.
    #[inline(always)]
    fn load(&mut self, reg: u32, value: u32, before: u32) {
        self.set(reg, before);
        self.load_reg = reg;
        self.load_value = value;
    }

    fn cop0(&self, n: u32, irq: u32) -> u32 {
        match n {
            3 => self.debug[0],
            5 => self.debug[1],
            6 => self.tar,
            7 => self.debug[2],
            8 => self.bad,
            9 => self.debug[3],
            11 => self.debug[4],
            12 => self.sr,
            13 => self.cause | irq,
            14 => self.epc,
            15 => 2,
            _ => 0,
        }
    }

    fn set_cop0(&mut self, n: u32, value: u32) {
        match n {
            3 => self.debug[0] = value,
            5 => self.debug[1] = value,
            7 => self.debug[2] = value,
            9 => self.debug[3] = value,
            11 => self.debug[4] = value,
            12 => self.sr = value & 0xf27f_ff3f,
            13 => self.cause = self.cause & !0x300 | value & 0x300,
            _ => {}
        }
    }

    /// Run one opcode.
    #[inline]
    pub fn step<B: Bus>(&mut self, bus: &mut B) {
        let pc = self.pc;
        let (slot, taken) = (self.slot, self.taken);
        if self.sr & 1 != 0 && (self.cause | bus.irq()) & self.sr & 0xff00 != 0 {
            // A GTE command that is about to run runs first: the hardware
            // does it, and kernels skip it on the way back.
            let gte = pc & 3 == 0 && bus.fetch(pc).is_some_and(|op| op >> 25 == 0x25);
            if !gte {
                return self.raise(INTERRUPT, pc, slot, taken, 0);
            }
        }
        if pc & 3 != 0 {
            self.bad = pc;
            return self.raise(LOAD_ADDRESS, pc, slot, taken, 0);
        }
        let Some(op) = bus.fetch(pc) else {
            return self.raise(FETCH_BUS, pc, slot, taken, 0);
        };
        self.slot = false;
        self.taken = false;
        self.pc = self.next;
        self.next = self.next.wrapping_add(4);

        let (rs, rt, rd) = (op >> 21 & 31, op >> 16 & 31, op >> 11 & 31);
        let s = self.r[rs as usize];
        let t = self.r[rt as usize];
        self.finish_load();

        let simm = op as i16 as i32 as u32;
        let uimm = op & 0xffff;
        macro_rules! raise {
            ($code:expr) => {
                raise!($code, 0)
            };
            ($code:expr, $unit:expr) => {
                return self.raise($code, pc, slot, taken, $unit)
            };
        }
        macro_rules! address {
            ($align:expr, $code:expr) => {{
                let a = s.wrapping_add(simm);
                if a & ($align - 1) != 0 {
                    self.bad = a;
                    raise!($code);
                }
                a
            }};
        }

        match op >> 26 {
            0x00 => match op & 0x3f {
                0x00 => self.set(rd, t << (op >> 6 & 31)),
                0x02 => self.set(rd, t >> (op >> 6 & 31)),
                0x03 => self.set(rd, (t as i32 >> (op >> 6 & 31)) as u32),
                0x04 => self.set(rd, t << (s & 31)),
                0x06 => self.set(rd, t >> (s & 31)),
                0x07 => self.set(rd, (t as i32 >> (s & 31)) as u32),
                0x08 | 0x09 => {
                    if op & 1 != 0 {
                        self.set(rd, self.next);
                    }
                    self.slot = true;
                    self.taken = true;
                    self.next = s;
                }
                0x0c => raise!(SYSCALL),
                0x0d => raise!(BREAK),
                0x10 => {
                    bus.wait_until(self.hilo_at);
                    self.set(rd, self.hi);
                }
                0x11 => self.hi = s,
                0x12 => {
                    bus.wait_until(self.hilo_at);
                    self.set(rd, self.lo);
                }
                0x13 => self.lo = s,
                0x18 => {
                    let v = (s as i32 as i64 * t as i32 as i64) as u64;
                    (self.hi, self.lo) = ((v >> 32) as u32, v as u32);
                    let size = (s ^ (s as i32 >> 31) as u32).leading_zeros();
                    self.hilo_at = bus.clock() + multiply_cycles(size);
                }
                0x19 => {
                    let v = s as u64 * t as u64;
                    (self.hi, self.lo) = ((v >> 32) as u32, v as u32);
                    self.hilo_at = bus.clock() + multiply_cycles(s.leading_zeros());
                }
                0x1a => {
                    let (n, d) = (s as i32, t as i32);
                    (self.hi, self.lo) = if d == 0 {
                        (s, if n < 0 { 1 } else { u32::MAX })
                    } else {
                        (n.wrapping_rem(d) as u32, n.wrapping_div(d) as u32)
                    };
                    self.hilo_at = bus.clock() + 36;
                }
                0x1b => {
                    (self.hi, self.lo) = if t == 0 { (s, u32::MAX) } else { (s % t, s / t) };
                    self.hilo_at = bus.clock() + 36;
                }
                0x20 => match (s as i32).checked_add(t as i32) {
                    Some(v) => self.set(rd, v as u32),
                    None => raise!(OVERFLOW),
                },
                0x21 => self.set(rd, s.wrapping_add(t)),
                0x22 => match (s as i32).checked_sub(t as i32) {
                    Some(v) => self.set(rd, v as u32),
                    None => raise!(OVERFLOW),
                },
                0x23 => self.set(rd, s.wrapping_sub(t)),
                0x24 => self.set(rd, s & t),
                0x25 => self.set(rd, s | t),
                0x26 => self.set(rd, s ^ t),
                0x27 => self.set(rd, !(s | t)),
                0x2a => self.set(rd, ((s as i32) < t as i32) as u32),
                0x2b => self.set(rd, (s < t) as u32),
                _ => raise!(RESERVED),
            },
            0x01 => {
                // bltz, bgez, and their linking forms, which link either way.
                let taken = (s as i32) < 0;
                let taken = taken ^ (rt & 1 != 0);
                if rt & 0x1e == 0x10 {
                    self.set(31, self.next);
                }
                self.branch(bus, taken, op);
            }
            0x02 | 0x03 => {
                if op >> 26 == 3 {
                    self.set(31, self.next);
                }
                self.slot = true;
                self.taken = true;
                self.next = self.pc & 0xf000_0000 | (op & 0x3ff_ffff) << 2;
            }
            0x04 => self.branch(bus, s == t, op),
            0x05 => self.branch(bus, s != t, op),
            0x06 => self.branch(bus, s as i32 <= 0, op),
            0x07 => self.branch(bus, s as i32 > 0, op),
            0x08 => match (s as i32).checked_add(simm as i32) {
                Some(v) => self.set(rt, v as u32),
                None => raise!(OVERFLOW),
            },
            0x09 => self.set(rt, s.wrapping_add(simm)),
            0x0a => self.set(rt, ((s as i32) < simm as i32) as u32),
            0x0b => self.set(rt, (s < simm) as u32),
            0x0c => self.set(rt, s & uimm),
            0x0d => self.set(rt, s | uimm),
            0x0e => self.set(rt, s ^ uimm),
            0x0f => self.set(rt, uimm << 16),
            0x10 => {
                // Coprocessor 0 works in kernel mode whatever its bit says.
                if self.sr & 1 << 28 == 0 && self.sr & 2 != 0 {
                    raise!(COPROCESSOR, 0);
                }
                match rs {
                    0 => {
                        let v = self.cop0(rd, bus.irq());
                        self.load(rt, v, t);
                    }
                    4 => {
                        self.idle.pc = 0;
                        self.set_cop0(rd, t);
                    }
                    0x10.. if op & 0x3f == 0x10 => self.leave_exception(),
                    _ => {}
                }
            }
            0x12 => {
                if self.sr & 1 << 30 == 0 {
                    raise!(COPROCESSOR, 2);
                }
                bus.wait_until(self.gte_at);
                self.idle.pc = 0;
                match rs {
                    0 => {
                        let v = self.gte.data(rd as usize);
                        self.load(rt, v, t);
                    }
                    2 => {
                        let v = self.gte.control(rd as usize);
                        self.load(rt, v, t);
                    }
                    4 => self.gte.set_data(rd as usize, t),
                    6 => self.gte.set_control(rd as usize, t),
                    0x10.. => {
                        let cycles = self.gte.command(op);
                        self.gte_at = bus.clock() + cycles as u64;
                    }
                    _ => {}
                }
            }
            0x11 | 0x13 => {
                let unit = op >> 26 & 3;
                if self.sr & 1 << (28 + unit) == 0 {
                    raise!(COPROCESSOR, unit);
                }
            }
            0x20 => {
                let a = s.wrapping_add(simm);
                let v = bus.read8(a) as i8 as i32 as u32;
                self.load(rt, v, t);
            }
            0x21 => {
                let a = address!(2, LOAD_ADDRESS);
                let v = bus.read16(a) as i16 as i32 as u32;
                self.load(rt, v, t);
            }
            0x22 | 0x26 => {
                // These take the register as a load before them leaves it.
                let a = s.wrapping_add(simm);
                let v = bus.read32(a & !3);
                let old = self.r[rt as usize];
                let bits = (a & 3) * 8;
                let v = if op >> 26 == 0x22 {
                    old & (0x00ff_ffffu32 >> bits) | v << (24 - bits)
                } else {
                    old & !(u32::MAX >> bits) | v >> bits
                };
                self.load(rt, v, t);
            }
            0x23 => {
                let a = address!(4, LOAD_ADDRESS);
                let v = bus.read32(a);
                self.load(rt, v, t);
            }
            0x24 => {
                let v = bus.read8(s.wrapping_add(simm)) as u32;
                self.load(rt, v, t);
            }
            0x25 => {
                let a = address!(2, LOAD_ADDRESS);
                let v = bus.read16(a) as u32;
                self.load(rt, v, t);
            }
            0x28 => {
                let a = s.wrapping_add(simm);
                if self.sr & ISOLATE_CACHE != 0 {
                    bus.write_cache(a);
                } else {
                    bus.write8(a, t);
                }
            }
            0x29 => {
                let a = address!(2, STORE_ADDRESS);
                if self.sr & ISOLATE_CACHE != 0 {
                    bus.write_cache(a);
                } else {
                    bus.write16(a, t);
                }
            }
            0x2a | 0x2e => {
                let a = s.wrapping_add(simm);
                if self.sr & ISOLATE_CACHE == 0 {
                    let old = bus.read32(a & !3);
                    let bits = (a & 3) * 8;
                    let v = if op >> 26 == 0x2a {
                        old & !(u32::MAX >> (24 - bits)) | t >> (24 - bits)
                    } else {
                        old & !(u32::MAX << bits) | t << bits
                    };
                    bus.write32(a & !3, v);
                }
            }
            0x2b => {
                let a = address!(4, STORE_ADDRESS);
                if self.sr & ISOLATE_CACHE != 0 {
                    bus.write_cache(a);
                } else {
                    bus.write32(a, t);
                }
            }
            0x32 => {
                if self.sr & 1 << 30 == 0 {
                    raise!(COPROCESSOR, 2);
                }
                let a = address!(4, LOAD_ADDRESS);
                bus.wait_until(self.gte_at);
                let v = bus.read32(a);
                self.idle.pc = 0;
                self.gte.set_data(rt as usize, v);
            }
            0x3a => {
                if self.sr & 1 << 30 == 0 {
                    raise!(COPROCESSOR, 2);
                }
                let a = address!(4, STORE_ADDRESS);
                bus.wait_until(self.gte_at);
                bus.write32(a, self.gte.data(rt as usize));
            }
            0x30 | 0x31 | 0x33 | 0x38 | 0x39 | 0x3b => {
                // The coprocessors that are not there.
                let unit = op >> 26 & 3;
                if self.sr & 1 << (28 + unit) == 0 {
                    raise!(COPROCESSOR, unit);
                }
            }
            0x3f if bus.kernel_call(self, op) => {}
            _ => raise!(RESERVED),
        }
    }

    pub fn sync(&mut self, s: &mut Sync) {
        self.idle.pc = 0;
        crate::fields!(
            s, self.r, self.hi, self.lo, self.pc, self.next, self.load_reg, self.load_value, self.slot, self.taken,
            self.sr, self.cause, self.epc, self.bad, self.tar, self.debug, self.hilo_at, self.gte_at,
        );
        self.gte.sync(s);
    }
}

/// How long `mult` takes: it looks at how large the first number is.
fn multiply_cycles(leading: u32) -> u64 {
    match leading {
        21.. => 6,
        12.. => 9,
        _ => 13,
    }
}
