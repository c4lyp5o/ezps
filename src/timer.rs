//! The three counters. Each one is brought up to date when somebody looks,
//! or when it is about to interrupt.

use crate::state::Sync;

const RESET_AT_TARGET: u32 = 1 << 3;
const IRQ_TARGET: u32 = 1 << 4;
const IRQ_END: u32 = 1 << 5;
const REPEAT: u32 = 1 << 6;
const TOGGLE: u32 = 1 << 7;
/// Low while it asks for an interrupt.
const NO_REQUEST: u32 = 1 << 10;
const AT_TARGET: u32 = 1 << 11;
const AT_END: u32 = 1 << 12;

#[derive(Clone, Copy, Default)]
pub struct Timer {
    count: u32,
    mode: u32,
    target: u32,
    /// It has interrupted since the mode was set.
    fired: bool,
    /// Held by its sync mode.
    pub paused: bool,
    /// Counts `num / den` for each processor cycle; `num` is 0 when something
    /// else makes it count.
    num: u64,
    den: u64,
    part: u64,
    seen: u64,
}

impl Timer {
    /// The clock source bits of the mode.
    pub fn source(&self) -> u32 {
        self.mode >> 8 & 3
    }

    /// The sync mode, or `None` with sync off.
    pub fn sync_mode(&self) -> Option<u32> {
        (self.mode & 1 != 0).then_some(self.mode >> 1 & 3)
    }

    pub fn set_rate(&mut self, num: u64, den: u64) {
        if (num, den) != (self.num, self.den) {
            (self.num, self.den, self.part) = (num, den, 0);
        }
    }

    /// Bring the count to `now`. True when it interrupts.
    pub fn run(&mut self, now: u64) -> bool {
        let time = now.saturating_sub(self.seen);
        self.seen = now;
        if self.num == 0 || self.paused {
            return false;
        }
        let total = self.part + time * self.num;
        self.part = total % self.den;
        self.advance(total / self.den)
    }

    /// Count `ticks` more.
    pub fn advance(&mut self, mut ticks: u64) -> bool {
        let reset = self.mode & RESET_AT_TARGET != 0;
        let mut irq = false;
        while ticks > 0 {
            if reset && self.count == self.target || self.count == 0xffff {
                self.count = 0;
                ticks -= 1;
                if self.target == 0 {
                    irq |= self.reach(AT_TARGET, IRQ_TARGET);
                    if reset {
                        break;
                    }
                }
                // Whole rounds change nothing but the flags.
                let round = if reset { self.target as u64 + 1 } else { 0x1_0000 };
                if ticks > 3 * round {
                    ticks = 2 * round + ticks % round;
                }
                continue;
            }
            let end = if self.count < self.target { self.target } else { 0xffff };
            let step = ticks.min((end - self.count) as u64);
            self.count += step as u32;
            ticks -= step;
            if self.count == self.target {
                irq |= self.reach(AT_TARGET, IRQ_TARGET);
            }
            if self.count == 0xffff {
                irq |= self.reach(AT_END, IRQ_END);
            }
        }
        irq
    }

    fn reach(&mut self, flag: u32, enable: u32) -> bool {
        self.mode |= flag;
        if self.mode & enable == 0 || self.fired && self.mode & REPEAT == 0 {
            return false;
        }
        self.fired = true;
        if self.mode & TOGGLE != 0 {
            self.mode ^= NO_REQUEST;
            return self.mode & NO_REQUEST == 0;
        }
        true
    }

    /// When it interrupts next, if it runs by the clock.
    pub fn next(&self) -> u64 {
        let wants = self.mode & (IRQ_TARGET | IRQ_END) != 0 && (!self.fired || self.mode & REPEAT != 0);
        if !wants || self.num == 0 || self.paused {
            return u64::MAX;
        }
        let round = if self.mode & RESET_AT_TARGET != 0 { self.target + 1 } else { 0x1_0000 };
        let to = |point: u32| if point > self.count { point - self.count } else { point + round.max(self.count + 1) - self.count };
        let mut ticks = u32::MAX;
        if self.mode & IRQ_TARGET != 0 {
            ticks = ticks.min(to(self.target));
        }
        if self.mode & IRQ_END != 0 {
            ticks = ticks.min(to(0xffff));
        }
        // Not more often than a program could notice.
        self.seen + ((ticks as u64 * self.den).saturating_sub(self.part)).div_ceil(self.num).max(16)
    }

    pub fn reset_count(&mut self) {
        self.count = 0;
        self.part = 0;
    }

    /// Its registers; the caller has run it first.
    pub fn read(&mut self, reg: u32) -> u32 {
        match reg {
            0 => self.count,
            1 => {
                let v = self.mode;
                self.mode &= !(AT_TARGET | AT_END);
                v
            }
            2 => self.target,
            _ => 0,
        }
    }

    pub fn write(&mut self, reg: u32, v: u32) {
        match reg {
            0 => {
                self.count = v & 0xffff;
                self.part = 0;
            }
            1 => {
                self.mode = v & 0x3ff | NO_REQUEST;
                self.reset_count();
                self.fired = false;
                self.paused = false;
            }
            2 => self.target = v & 0xffff,
            _ => {}
        }
    }

    pub fn sync(&mut self, s: &mut Sync) {
        crate::fields!(
            s, self.count, self.mode, self.target, self.fired, self.paused, self.num, self.den, self.part, self.seen,
        );
        self.den = self.den.max(1);
        self.count &= 0xffff;
        self.target &= 0xffff;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_counts_to_the_target_and_starts_again() {
        let mut t = Timer::default();
        t.set_rate(1, 1);
        t.write(2, 9);
        t.write(1, RESET_AT_TARGET | IRQ_TARGET | REPEAT);
        assert!(!t.run(8));
        assert_eq!((t.read(0), t.next()), (8, 8 + 16));
        assert!(t.run(9));
        assert_eq!(t.read(1) & (AT_TARGET | AT_END), AT_TARGET);
        assert_eq!(t.read(1) & AT_TARGET, 0, "reading clears it");
        assert!(!t.run(10));
        assert_eq!(t.read(0), 0);
        t.run(1_000_005);
        assert_eq!(t.read(0), 5);
    }

    #[test]
    fn once_means_once_and_a_toggle_asks_every_second_time() {
        let mut t = Timer::default();
        t.set_rate(1, 8);
        t.write(2, 100);
        t.write(1, RESET_AT_TARGET | IRQ_TARGET);
        assert_eq!(t.next(), 800);
        assert!(t.run(800));
        assert_eq!(t.next(), u64::MAX);
        assert!(!t.run(5000));
        t.write(1, RESET_AT_TARGET | IRQ_TARGET | REPEAT | TOGGLE);
        assert!(t.advance(100));
        assert!(!t.advance(101));
        assert!(t.advance(101));
    }
}
