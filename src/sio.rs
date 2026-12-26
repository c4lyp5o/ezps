//! The serial port that controllers and memory cards share: a byte out and a
//! byte in at a time, with an acknowledge that asks for the next one.

use crate::state::Sync;

/// Buttons, as a controller sends them (there 0 is pressed; here 1 is).
pub mod button {
    pub const SELECT: u16 = 1;
    pub const L3: u16 = 1 << 1;
    pub const R3: u16 = 1 << 2;
    pub const START: u16 = 1 << 3;
    pub const UP: u16 = 1 << 4;
    pub const RIGHT: u16 = 1 << 5;
    pub const DOWN: u16 = 1 << 6;
    pub const LEFT: u16 = 1 << 7;
    pub const L2: u16 = 1 << 8;
    pub const R2: u16 = 1 << 9;
    pub const L1: u16 = 1 << 10;
    pub const R1: u16 = 1 << 11;
    pub const TRIANGLE: u16 = 1 << 12;
    pub const CIRCLE: u16 = 1 << 13;
    pub const CROSS: u16 = 1 << 14;
    pub const SQUARE: u16 = 1 << 15;
}

/// What a player holds: the buttons, and the sticks (0 to 255, 128 between)
/// as right x, right y, left x, left y.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Input {
    pub buttons: u16,
    pub sticks: [u8; 4],
}

impl Default for Input {
    fn default() -> Self {
        Self { buttons: 0, sticks: [128; 4] }
    }
}

/// A DualShock.
#[derive(Clone, Default)]
pub struct Pad {
    pub plugged: bool,
    pub input: Input,
    pub analog: bool,
    locked: bool,
    config: bool,
    /// Which byte of a read carries each motor's strength.
    motor_map: [u8; 6],
    /// The small and the large motor, 0 to 255.
    pub motors: [u8; 2],
    step: usize,
    command: u8,
    reply: Vec<u8>,
}

impl Pad {
    /// What it is and how many bytes it sends.
    fn id(&self) -> u8 {
        if self.config {
            0xf3
        } else if self.analog {
            0x73
        } else {
            0x41
        }
    }

    fn state(&self) -> Vec<u8> {
        let mut out = (!self.input.buttons).to_le_bytes().to_vec();
        if self.analog || self.config {
            out.extend(self.input.sticks);
        } else {
            // Without its sticks there is nothing for L3 and R3 to press.
            out[0] |= 6;
        }
        out
    }

    /// The player pressed the ANALOG button.
    pub fn toggle_analog(&mut self) {
        if !self.locked {
            self.analog = !self.analog;
        }
    }

    /// A byte in, a byte out, and whether it wants more.
    fn exchange(&mut self, v: u8) -> (u8, bool) {
        let step = self.step;
        self.step += 1;
        match step {
            0 => {
                self.command = v;
                let known = matches!(v, 0x42 | 0x43) || self.config && matches!(v, 0x40..=0x4f);
                (self.id(), known)
            }
            1 => {
                let v = self.command;
                self.reply = match v {
                    0x42 => self.state(),
                    0x43 if !self.config => self.state(),
                    0x45 => vec![1, 2, self.analog as u8, 2, 1, 0],
                    0x46 | 0x47 | 0x4c => vec![0; 6],
                    0x4d => self.motor_map.to_vec(),
                    _ => vec![0; 6],
                };
                (0x5a, true)
            }
            _ => {
                let i = step - 2;
                let out = self.reply.get(i).copied().unwrap_or(0);
                self.take(i, v);
                (out, i + 1 < self.reply.len())
            }
        }
    }

    /// Byte `i` of a command's data.
    fn take(&mut self, i: usize, v: u8) {
        match (self.command, i) {
            (0x42, _) => match self.motor_map.get(i) {
                Some(0) => self.motors[0] = if v & 1 != 0 { 255 } else { 0 },
                Some(1) => self.motors[1] = v,
                _ => {}
            },
            (0x43, 0) => self.config = v == 1,
            (0x44, 0) => self.analog = v == 1,
            (0x44, 1) => self.locked = v == 3,
            (0x46, 0) => self.reply = if v == 0 { vec![0, 0, 1, 2, 0, 10] } else { vec![0, 0, 1, 1, 1, 0x14] },
            (0x47, 0) => self.reply = vec![0, 0, 2, 0, 1, 0],
            (0x4c, 0) => self.reply = vec![0, 0, 0, if v == 0 { 4 } else { 7 }, 0, 0],
            (0x4d, _) => {
                if let Some(m) = self.motor_map.get_mut(i) {
                    *m = v;
                }
            }
            _ => {}
        }
    }

    /// Read it in one go, as the kernel does: what it is, then its data.
    pub fn poll(&mut self, motors: [u8; 2]) -> Option<Vec<u8>> {
        if !self.plugged {
            return None;
        }
        self.step = 0;
        let mut out = vec![self.exchange(0x42).0];
        self.exchange(0);
        let mut i = 0;
        loop {
            let (v, more) = self.exchange(motors.get(i).copied().unwrap_or(0));
            out.push(v);
            i += 1;
            if !more {
                return Some(out);
            }
        }
    }

    fn sync(&mut self, s: &mut Sync) {
        crate::fields!(
            s, self.analog, self.locked, self.config, self.motor_map, self.step, self.command, self.reply,
        );
    }
}

pub const CARD_SIZE: usize = 128 * 1024;

/// A memory card: 1024 sectors of 128 bytes.
#[derive(Clone, Default)]
pub struct Card {
    /// The contents, or empty with no card in.
    pub data: Vec<u8>,
    /// Counts writes, so the front end knows when to keep it.
    pub writes: u64,
    flag: u8,
    step: usize,
    command: u8,
    sector: u16,
    sum: u8,
    buffer: Vec<u8>,
}

impl Card {
    /// A card as from the shop: formatted, with nothing on it.
    pub fn blank() -> Vec<u8> {
        let mut data = vec![0; CARD_SIZE];
        let seal = |s: &mut [u8]| s[127] = s[..127].iter().fold(0, |a, b| a ^ b);
        data[..2].copy_from_slice(b"MC");
        seal(&mut data[..128]);
        for i in 1..=15 {
            let s = &mut data[i * 128..][..128];
            s[0] = 0xa0;
            s[8..10].fill(0xff);
            seal(s);
        }
        for i in 16..36 {
            let s = &mut data[i * 128..][..128];
            s[..4].fill(0xff);
            s[8..10].fill(0xff);
            seal(s);
        }
        let first = data[..128].to_vec();
        data[63 * 128..][..128].copy_from_slice(&first);
        data
    }

    /// Put a card in, or take it out with no data.
    pub fn insert(&mut self, data: Vec<u8>) {
        self.data = if data.len() == CARD_SIZE { data } else { Vec::new() };
        self.flag = 8;
    }

    /// It was put in, and nothing was written to it since.
    pub fn is_new(&self) -> bool {
        self.flag & 8 != 0
    }

    pub fn seen(&mut self) {
        self.flag &= !8;
    }

    pub fn write_sector(&mut self, sector: usize, data: &[u8]) {
        let to = &mut self.data[sector * 128..][..128];
        if to != data {
            to.copy_from_slice(data);
            self.writes += 1;
        }
        self.flag &= !8;
    }

    fn exchange(&mut self, v: u8) -> (u8, bool) {
        let step = self.step;
        self.step += 1;
        match (step, self.command) {
            (0, _) => {
                self.command = v;
                (self.flag, matches!(v, b'R' | b'W' | b'S'))
            }
            (1, _) => (0x5a, true),
            (2, _) => (0x5d, true),
            (3, b'S') => (0x5c, true),
            (4, b'S') => (0x5d, true),
            (n @ 5..=8, b'S') => ([4, 0, 0, 0x80][n - 5], n < 8),
            (3, _) => {
                self.sector = (v as u16) << 8;
                self.sum = v;
                (0, true)
            }
            (4, _) => {
                self.sector |= v as u16;
                self.sum ^= v;
                self.buffer.clear();
                (self.sector as u8, true)
            }
            (5, b'R') => (0x5c, true),
            (6, b'R') => (0x5d, true),
            (7, b'R') => {
                if self.sector > 0x3ff {
                    return (0xff, false);
                }
                ((self.sector >> 8) as u8, true)
            }
            (8, b'R') => (self.sector as u8, true),
            (n @ 9..137, b'R') => {
                let v = self.data[self.sector as usize * 128 + n - 9];
                self.sum ^= v;
                (v, true)
            }
            (137, b'R') => (self.sum, true),
            (138, b'R') => (0x47, false),
            (5..133, b'W') => {
                self.buffer.push(v);
                self.sum ^= v;
                (0, true)
            }
            (133, b'W') => {
                self.sum ^= v;
                (0, true)
            }
            (134, b'W') => (0x5c, true),
            (135, b'W') => (0x5d, true),
            (136, b'W') => {
                let result = if self.sector > 0x3ff {
                    0xff
                } else if self.sum != 0 {
                    0x4e
                } else {
                    let data = std::mem::take(&mut self.buffer);
                    self.write_sector(self.sector as usize, &data);
                    0x47
                };
                (result, false)
            }
            _ => (0xff, false),
        }
    }

    fn sync(&mut self, s: &mut Sync) {
        // The contents too: a game that goes back in time finds the card it knew.
        let before = self.data.clone();
        crate::fields!(s, self.data, self.flag, self.step, self.command, self.sector, self.sum, self.buffer);
        if !self.data.is_empty() && self.data.len() != CARD_SIZE {
            s.fail("the state's memory card has the wrong size");
            self.data = before;
        } else if self.data != before {
            self.writes += 1;
        }
    }
}

/// Who is being talked to.
#[derive(Clone, Copy, PartialEq, Default)]
enum Talking {
    #[default]
    Nobody,
    Pad,
    Card,
    /// Nobody there, or finished: until the select line goes up.
    Done,
}

#[derive(Default)]
pub struct Sio {
    pub pads: [Pad; 2],
    pub cards: [Card; 2],
    mode: u16,
    control: u16,
    baud: u16,
    talking: Talking,
    received: Option<u8>,
    sending: Option<u8>,
    queued: Option<u8>,
    done_at: Option<u64>,
    ack_at: Option<u64>,
    ack_end: u64,
    irq: bool,
    /// The interrupt line went up since the bus last looked.
    pub raise: bool,
}

const TX_ENABLE: u16 = 1;
const SELECT: u16 = 2;
const ACK_IRQ: u16 = 1 << 12;

impl Sio {
    pub fn next(&self) -> u64 {
        self.done_at.unwrap_or(u64::MAX).min(self.ack_at.unwrap_or(u64::MAX))
    }

    pub fn run(&mut self, now: u64) {
        if self.ack_at.is_some_and(|t| t <= now) {
            self.ack_at = None;
            self.ack_end = now + 100;
            if self.control & ACK_IRQ != 0 && !self.irq {
                self.irq = true;
                self.raise = true;
            }
        }
        if self.done_at.is_some_and(|t| t <= now) {
            self.done_at = None;
            let v = self.sending.take().unwrap_or(0);
            let (answer, more) = self.exchange(v);
            self.received = Some(answer);
            if more {
                let wait = if self.talking == Talking::Card { 170 } else { 450 };
                self.ack_at = Some(now + wait);
            }
            if let Some(v) = self.queued.take() {
                self.send(v, now);
            }
        }
    }

    fn send(&mut self, v: u8, now: u64) {
        self.sending = Some(v);
        self.done_at = Some(now + 8 * (self.baud as u64).max(0x20));
    }

    fn exchange(&mut self, v: u8) -> (u8, bool) {
        let slot = (self.control >> 13 & 1) as usize;
        if self.control & SELECT == 0 {
            return (0xff, false);
        }
        let (pad, card) = (&mut self.pads[slot], &mut self.cards[slot]);
        let answer = match self.talking {
            Talking::Nobody => {
                self.talking = match v {
                    0x01 if pad.plugged => Talking::Pad,
                    0x81 if !card.data.is_empty() => Talking::Card,
                    _ => Talking::Done,
                };
                pad.step = 0;
                card.step = 0;
                card.command = 0;
                return (0xff, self.talking != Talking::Done);
            }
            Talking::Pad => pad.exchange(v),
            Talking::Card => card.exchange(v),
            Talking::Done => (0xff, false),
        };
        if !answer.1 {
            self.talking = Talking::Done;
        }
        answer
    }

    pub fn read(&mut self, a: u32, now: u64) -> u32 {
        match a & 0xe {
            0 => 0xffff_ff00 | self.received.take().unwrap_or(0xff) as u32,
            4 => {
                (self.queued.is_none() as u32)
                    | (self.received.is_some() as u32) << 1
                    | ((self.sending.is_none() && self.queued.is_none()) as u32) << 2
                    | ((now < self.ack_end) as u32) << 7
                    | (self.irq as u32) << 9
            }
            8 => self.mode as u32,
            10 => self.control as u32,
            14 => self.baud as u32,
            _ => 0,
        }
    }

    pub fn write(&mut self, a: u32, v: u32, now: u64) {
        match a & 0xe {
            0 => {
                if self.control & TX_ENABLE == 0 {
                    return;
                }
                if self.sending.is_some() {
                    self.queued = Some(v as u8);
                } else {
                    self.send(v as u8, now);
                }
            }
            8 => self.mode = v as u16 & 0x13f,
            10 => {
                let v = v as u16;
                if v & 0x40 != 0 {
                    (self.mode, self.control, self.baud) = (0, 0, 0);
                    (self.received, self.sending, self.queued) = (None, None, None);
                    (self.done_at, self.ack_at, self.irq) = (None, None, false);
                    self.talking = Talking::Nobody;
                    return;
                }
                if v & 0x10 != 0 {
                    self.irq = false;
                }
                if v & SELECT == 0 || (v ^ self.control) & 0x2000 != 0 {
                    self.talking = Talking::Nobody;
                    self.ack_at = None;
                }
                self.control = v & !0x50;
            }
            14 => self.baud = v as u16,
            _ => {}
        }
    }

    pub fn sync(&mut self, s: &mut Sync) {
        for p in &mut self.pads {
            p.sync(s);
        }
        for c in &mut self.cards {
            c.sync(s);
        }
        let mut talking = self.talking as u8;
        let byte = |v: Option<u8>| v.map_or(-1, |v| v as i16);
        let mut bytes = [byte(self.received), byte(self.sending), byte(self.queued)];
        let mut times = [self.done_at.unwrap_or(u64::MAX), self.ack_at.unwrap_or(u64::MAX)];
        crate::fields!(
            s, self.mode, self.control, self.baud, talking, bytes, times, self.ack_end, self.irq, self.raise,
        );
        [self.received, self.sending, self.queued] = bytes.map(|v| u8::try_from(v).ok());
        [self.done_at, self.ack_at] = times.map(|t| (t != u64::MAX).then_some(t));
        self.talking = [Talking::Nobody, Talking::Pad, Talking::Card, Talking::Done][talking as usize & 3];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Send bytes the way a game does, waiting for each acknowledge.
    fn talk(sio: &mut Sio, bytes: &[u8]) -> Vec<u8> {
        sio.write(14, 0x88, 0);
        sio.write(10, 0, 0);
        sio.write(10, 0x1003, 0);
        let mut now = 0;
        let mut out = Vec::new();
        for &b in bytes {
            sio.write(0, b as u32, now);
            now = sio.next();
            sio.run(now);
            out.push(sio.read(0, now) as u8);
            if sio.ack_at.is_none() {
                break;
            }
            now = sio.next();
            sio.run(now);
            assert!(std::mem::take(&mut sio.raise));
            sio.write(10, 0x1013, now);
        }
        out
    }

    #[test]
    fn a_digital_pad_then_an_analog_one() {
        let mut sio = Sio::default();
        assert_eq!(talk(&mut sio, &[1, 0x42]), [0xff], "nothing is plugged in");
        sio.pads[0].plugged = true;
        sio.pads[0].input = Input { buttons: button::CROSS | button::UP, sticks: [1, 2, 3, 4] };
        assert_eq!(talk(&mut sio, &[1, 0x42, 0, 0, 0, 9]), [0xff, 0x41, 0x5a, 0xef, 0xbf]);
        // Into the settings, sticks on and locked, and out again.
        talk(&mut sio, &[1, 0x43, 0, 1, 0]);
        assert_eq!(talk(&mut sio, &[1, 0x45, 0, 0, 0, 0, 0, 0, 0]), [0xff, 0xf3, 0x5a, 1, 2, 0, 2, 1, 0]);
        talk(&mut sio, &[1, 0x44, 0, 1, 3, 0, 0, 0, 0]);
        talk(&mut sio, &[1, 0x4d, 0, 0, 1, 0xff, 0xff, 0xff, 0xff]);
        talk(&mut sio, &[1, 0x43, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(talk(&mut sio, &[1, 0x42, 0, 1, 99, 0, 0, 0, 0]), [0xff, 0x73, 0x5a, 0xef, 0xbf, 1, 2, 3, 4]);
        assert_eq!(sio.pads[0].motors, [255, 99]);
        sio.pads[0].toggle_analog();
        assert!(sio.pads[0].analog, "the game locked it");
    }

    #[test]
    fn a_card_keeps_what_is_written() {
        let mut sio = Sio::default();
        sio.cards[0].insert(Card::blank());
        let mut bytes = vec![0x81, b'W', 0, 0, 1, 2];
        bytes.extend([7u8; 128]);
        bytes.extend([1 ^ 2, 0, 0, 0]);
        let out = talk(&mut sio, &bytes);
        assert_eq!((out[1], out.last()), (8, Some(&0x47)));
        assert_eq!(sio.cards[0].writes, 1);
        let mut bytes = vec![0x81, b'R', 0, 0, 1, 2];
        bytes.extend([0; 134]);
        let out = talk(&mut sio, &bytes);
        assert_eq!(out[1], 0, "it is no longer new");
        assert_eq!(out[10..138], [7; 128]);
        assert_eq!(out[138..], [1 ^ 2, 0x47]);
        // A wrong sum changes nothing.
        let mut bytes = vec![0x81, b'W', 0, 0, 1, 2];
        bytes.extend([9u8; 128]);
        bytes.extend([0, 0, 0, 0]);
        assert_eq!(talk(&mut sio, &bytes).last(), Some(&0x4e));
        assert_eq!(sio.cards[0].data[0x102 * 128], 7);
    }

    #[test]
    fn a_blank_card_is_sealed() {
        for s in Card::blank().chunks(128).take(36) {
            assert_eq!(s.iter().fold(0, |a, b| a ^ b), 0);
        }
    }
}
