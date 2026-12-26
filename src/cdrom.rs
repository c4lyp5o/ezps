//! The CD-ROM drive: four byte-wide registers, a small processor behind them
//! that answers commands with numbered interrupts, and the sound it plays by
//! itself (CD audio and XA-ADPCM).

use std::collections::VecDeque;

use crate::disc::{Disc, LEAD, RAW, Sector, msf};
use crate::state::Sync;

/// Processor cycles in a second.
const SECOND: u64 = 33_868_800;
/// How long a first answer takes.
const ANSWER: u64 = 24_000;
const NEVER: u64 = u64::MAX;

// Bits of the status byte.
const ERROR: u8 = 1;
const MOTOR: u8 = 2;
const OPEN: u8 = 0x10;
const READ: u8 = 0x20;
const SEEK: u8 = 0x40;
const PLAY: u8 = 0x80;

/// What the drive does once the head is where it should be.
#[derive(Clone, Copy, PartialEq, Default, Debug)]
enum Doing {
    #[default]
    Nothing,
    Reading,
    Playing,
    /// A plain seek, which answers when it is done.
    Seeking,
}

#[derive(Default)]
pub struct Cdrom {
    pub disc: Option<Disc>,
    /// Told to games by GetID, and shown to the kernel.
    bank: u8,
    params: VecDeque<u8>,
    response: VecDeque<u8>,
    pub mask: u8,
    flag: u8,
    /// Interrupts that wait for the one before them to be acknowledged.
    waiting: VecDeque<(u8, Vec<u8>)>,
    deliver_at: u64,
    /// A command and when it answers.
    command: u8,
    command_at: u64,
    /// The second answer of a command.
    second: u8,
    second_at: u64,

    status: u8,
    mode: u8,
    filter: (u8, u8),
    target: u32,
    target_set: bool,
    /// The next sector under the head.
    position: u32,
    /// The sector the head was over last.
    last: u32,
    doing: Doing,
    seeking: bool,
    sector_at: u64,
    /// The header of the last sector read, for GetlocL.
    header: [u8; 8],
    header_ok: bool,
    /// The sector the last INT1 told of, and the one being taken by the game.
    ready: Vec<u8>,
    data: Vec<u8>,
    data_at: usize,
    last_track: u8,

    // Sound.
    volume: [u8; 4],
    volume_next: [u8; 4],
    muted: bool,
    adpcm_muted: bool,
    xa_history: [[i32; 2]; 2],
    /// The last samples in, for the change to 44.1 kHz, and where between them.
    xa_ring: [[i16; 4]; 2],
    xa_phase: u32,
    /// Sound for the SPU, 44.1 kHz, left and right.
    pub audio: VecDeque<(i16, i16)>,
}

fn from_bcd(v: u8) -> Option<u32> {
    (v & 15 < 10 && v >> 4 < 10).then_some((v >> 4) as u32 * 10 + (v & 15) as u32)
}

fn to_bcd(v: u8) -> u8 {
    ((v / 10) << 4) | (v % 10)
}

impl Cdrom {
    pub fn new(disc: Option<Disc>) -> Self {
        Self {
            status: if disc.is_some() { MOTOR } else { 0 },
            disc,
            deliver_at: NEVER,
            command_at: NEVER,
            second_at: NEVER,
            sector_at: NEVER,
            volume: [0x80, 0, 0x80, 0],
            volume_next: [0x80, 0, 0x80, 0],
            ..Self::default()
        }
    }

    /// Open the lid and put another disc in, or none.
    pub fn change_disc(&mut self, disc: Option<Disc>, now: u64) {
        self.disc = disc;
        self.stop();
        self.status = OPEN;
        self.waiting.clear();
        self.interrupt(5, vec![OPEN | ERROR, 8], now);
    }

    /// When something happens next.
    pub fn next(&self) -> u64 {
        self.deliver_at.min(self.command_at).min(self.second_at).min(self.sector_at)
    }

    /// The interrupt line.
    pub fn irq(&self) -> bool {
        self.flag & self.mask & 7 != 0
    }

    // ---- the registers -----------------------------------------------------

    pub fn read(&mut self, reg: u32) -> u8 {
        match reg {
            0 => {
                self.bank
                    | (self.params.is_empty() as u8) << 3
                    | ((self.params.len() < 16) as u8) << 4
                    | (!self.response.is_empty() as u8) << 5
                    | ((self.data_at < self.data.len()) as u8) << 6
                    | ((self.command_at != NEVER) as u8) << 7
            }
            1 => self.response.pop_front().unwrap_or(0),
            2 => self.data_byte(),
            _ if self.bank & 1 == 0 => self.mask | 0xe0,
            _ => self.flag | 0xe0,
        }
    }

    fn data_byte(&mut self) -> u8 {
        let v = self.data.get(self.data_at).copied();
        // Past the end, one byte near it repeats.
        let v = v.unwrap_or_else(|| {
            let back = if self.data.len() == 2048 { 8 } else { 4 };
            self.data.len().checked_sub(back).map_or(0, |i| self.data[i])
        });
        self.data_at += 1;
        v
    }

    /// A word for the DMA.
    pub fn data_word(&mut self) -> u32 {
        u32::from_le_bytes(std::array::from_fn(|_| self.data_byte()))
    }

    pub fn write(&mut self, reg: u32, v: u8, now: u64) {
        match (reg, self.bank) {
            (0, _) => self.bank = v & 3,
            (1, 0) => {
                self.command = v;
                self.command_at = now + if v == 0x0a { 60_000 } else { ANSWER };
            }
            (2, 0) => {
                if self.params.len() < 16 {
                    self.params.push_back(v);
                }
            }
            (3, 0) => {
                if v & 0x80 != 0 {
                    if self.data_at >= self.data.len() && !self.ready.is_empty() {
                        self.data = std::mem::take(&mut self.ready);
                        self.data_at = 0;
                    }
                } else {
                    self.data.clear();
                    self.data_at = 0;
                }
            }
            (2, 1) => self.mask = v & 0x1f,
            (3, 1) => {
                self.flag &= !(v & 0x1f);
                if v & 0x40 != 0 {
                    self.params.clear();
                }
                // The answer stays: some programs read it after this.
                if self.flag & 7 == 0 && !self.waiting.is_empty() {
                    self.deliver_at = now + 1_000;
                }
            }
            (2, 2) => self.volume_next[0] = v,
            (3, 2) => self.volume_next[1] = v,
            (1, 3) => self.volume_next[2] = v,
            (2, 3) => self.volume_next[3] = v,
            (3, 3) => {
                self.adpcm_muted = v & 1 != 0;
                if v & 0x20 != 0 {
                    self.volume = self.volume_next;
                }
            }
            _ => {}
        }
    }

    // ---- answers -----------------------------------------------------------

    fn interrupt(&mut self, kind: u8, response: Vec<u8>, now: u64) {
        if kind == 1 {
            // A new sector takes the place of one nobody fetched.
            self.waiting.retain(|(k, _)| *k != 1);
        }
        self.waiting.push_back((kind, response));
        if self.flag & 7 == 0 && self.deliver_at == NEVER {
            self.deliver_at = now;
        }
    }

    fn deliver(&mut self) {
        self.deliver_at = NEVER;
        if self.flag & 7 == 0
            && let Some((kind, response)) = self.waiting.pop_front()
        {
            self.flag |= kind;
            self.response = response.into();
        }
    }

    fn answer(&mut self, now: u64) {
        self.interrupt(3, vec![self.status], now);
    }

    fn refuse(&mut self, why: u8, now: u64) {
        self.interrupt(5, vec![self.status | ERROR, why], now);
    }

    /// Run everything that is due.
    pub fn run(&mut self, now: u64) {
        if self.sector_at <= now {
            let at = self.sector_at;
            self.sector_at = NEVER;
            self.sector(at, now);
        }
        // A command waits for the interrupt before it to be acknowledged.
        if self.command_at <= now {
            if self.flag & 7 != 0 || !self.waiting.is_empty() {
                self.command_at = now + 2_000;
            } else {
                self.command_at = NEVER;
                self.execute(now);
            }
        }
        if self.second_at <= now {
            self.second_at = NEVER;
            self.finish(now);
        }
        if self.deliver_at <= now {
            self.deliver();
        }
    }

    fn stop(&mut self) {
        self.doing = Doing::Nothing;
        self.seeking = false;
        self.sector_at = NEVER;
        self.second_at = NEVER;
        self.status &= !(READ | SEEK | PLAY);
        self.audio.clear();
    }

    fn sector_time(&self) -> u64 {
        SECOND / if self.mode & 0x80 != 0 { 150 } else { 75 }
    }

    /// Move the head to the last Setloc, if there is a new one, then `doing`.
    fn go(&mut self, doing: Doing, now: u64) {
        let mut wait = self.sector_time();
        if self.target_set {
            self.target_set = false;
            let far = self.target.abs_diff(self.position);
            if far != 0 {
                // From a few hundredths of a second to about one.
                wait += 200_000 + (28.0e6 * (far.min(330_000) as f64 / 330_000.0).sqrt()) as u64;
            }
            self.position = self.target;
        }
        self.stop();
        self.status |= MOTOR | SEEK;
        self.seeking = true;
        self.doing = doing;
        self.xa_history = [[0; 2]; 2];
        self.last_track = 0;
        self.sector_at = now + wait;
    }

    fn execute(&mut self, now: u64) {
        let params: Vec<u8> = self.params.drain(..).collect();
        let need = match self.command {
            0x02 => 3,
            0x0d => 2,
            0x0e | 0x12 | 0x14 | 0x19 => 1,
            _ => 0,
        };
        if params.len() < need {
            return self.refuse(0x20, now);
        }
        let ready = self.disc.is_some() && self.status & OPEN == 0;
        match self.command {
            0x01 => {
                self.answer(now);
                if self.disc.is_some() && self.status & OPEN != 0 {
                    self.status = MOTOR;
                }
            }
            0x02 => {
                let time = [from_bcd(params[0]), from_bcd(params[1]), from_bcd(params[2])];
                let [Some(m), Some(s @ 0..60), Some(f @ 0..75)] = time else { return self.refuse(0x10, now) };
                self.target = (m * 4500 + s * 75 + f).saturating_sub(LEAD);
                self.target_set = true;
                self.answer(now);
            }
            0x03 | 0x06 | 0x15 | 0x16 | 0x1b if !ready => self.refuse(0x80, now),
            0x03 => {
                self.answer(now);
                if let Some(track) = params.first().and_then(|&t| from_bcd(t)).filter(|&t| t > 0) {
                    let tracks = &self.disc.as_ref().unwrap().tracks;
                    if let Some(t) = tracks.iter().find(|t| t.number as u32 == track) {
                        self.target = t.start;
                        self.target_set = true;
                    }
                }
                self.go(Doing::Playing, now);
            }
            0x04 | 0x05 => {
                if self.doing != Doing::Playing {
                    return self.refuse(0x80, now);
                }
                self.answer(now);
                let step = 10 * crate::disc::PER_SECOND;
                self.position =
                    if self.command == 4 { self.position + step } else { self.position.saturating_sub(step) };
            }
            0x06 | 0x1b => {
                self.answer(now);
                // Already reading, and nowhere else to go: it goes on.
                if self.doing != Doing::Reading || self.target_set {
                    self.go(Doing::Reading, now);
                }
            }
            0x07 => {
                self.status |= MOTOR;
                self.answer(now);
                self.later(now, SECOND / 100);
            }
            0x08 => {
                self.answer(now);
                self.stop();
                self.status &= !MOTOR;
                self.later(now, SECOND / 20);
            }
            0x09 => {
                self.answer(now);
                let busy = self.doing != Doing::Nothing;
                self.stop();
                self.later(now, if busy { 1_000_000 } else { 7_000 });
            }
            0x0a => {
                self.answer(now);
                self.stop();
                self.mode = 0x20;
                self.status |= MOTOR * self.disc.is_some() as u8;
                // OpenBIOS gives up after 330,000 cycles.
                self.later(now, 200_000);
            }
            0x0b | 0x0c => {
                self.muted = self.command == 0x0b;
                self.answer(now);
            }
            0x0d => {
                self.filter = (params[0], params[1]);
                self.answer(now);
            }
            0x0e => {
                self.mode = params[0];
                self.answer(now);
            }
            0x0f => {
                let r = vec![self.status, self.mode, 0, self.filter.0, self.filter.1];
                self.interrupt(3, r, now);
            }
            0x10 => {
                if !self.header_ok || self.seeking {
                    return self.refuse(0x80, now);
                }
                self.interrupt(3, self.header.to_vec(), now);
            }
            0x11 => {
                if !ready {
                    return self.refuse(0x80, now);
                }
                let r = self.place(self.last).to_vec();
                self.interrupt(3, r, now);
            }
            0x12 => {
                self.answer(now);
                self.stop();
                self.second_at = now + SECOND / 5;
                self.second = if params[0] == 1 { 0x12 } else { 0xff };
            }
            0x13 => {
                let Some(d) = self.disc.as_ref().filter(|_| ready) else { return self.refuse(0x80, now) };
                let r = vec![self.status, to_bcd(d.tracks[0].number), to_bcd(d.tracks[d.tracks.len() - 1].number)];
                self.interrupt(3, r, now);
            }
            0x14 => {
                let Some(d) = self.disc.as_ref().filter(|_| ready) else { return self.refuse(0x80, now) };
                let at = match from_bcd(params[0]) {
                    Some(0) => Some(d.end()),
                    Some(n) => d.tracks.iter().find(|t| t.number as u32 == n).map(|t| t.start),
                    None => None,
                };
                let Some(at) = at else { return self.refuse(0x10, now) };
                let [m, s, _] = msf(at + LEAD);
                self.interrupt(3, vec![self.status, m, s], now);
            }
            0x15 | 0x16 => {
                self.answer(now);
                self.target_set |= self.target != self.position;
                self.go(Doing::Seeking, now);
            }
            0x19 => match params[0] {
                0x04 => {
                    self.status |= MOTOR;
                    self.answer(now);
                }
                0x05 => self.interrupt(3, vec![1, 1], now),
                0x20 => self.interrupt(3, vec![0x95, 0x05, 0x16, 0xc1], now),
                0x21 => self.interrupt(3, vec![0x08], now),
                0x22 => self.interrupt(3, b"for U/C".to_vec(), now),
                0x23..=0x25 => self.interrupt(3, b"CXD2545Q".to_vec(), now),
                _ => self.refuse(0x10, now),
            },
            0x1a => {
                if self.status & OPEN != 0 {
                    return self.refuse(0x80, now);
                }
                self.answer(now);
                self.later(now, 30_000);
            }
            0x1c => {
                self.answer(now);
                self.stop();
                self.mode = 0;
            }
            0x1e => {
                if !ready {
                    return self.refuse(0x80, now);
                }
                self.answer(now);
                self.stop();
                self.later(now, SECOND / 2);
            }
            _ => self.refuse(0x40, now),
        }
    }

    fn later(&mut self, now: u64, cycles: u64) {
        self.second = self.command;
        self.second_at = now + cycles;
    }

    /// The second answer of a command.
    fn finish(&mut self, now: u64) {
        match self.second {
            0x1a => {
                let r = match &self.disc {
                    None => (5, vec![8, 0x40, 0, 0, 0, 0, 0, 0]),
                    Some(d) if d.tracks[0].audio => (5, vec![0x0a, 0x90, 0, 0, 0, 0, 0, 0]),
                    Some(d) => {
                        // A disc without a licence text is somebody's own;
                        // it starts as on a console that takes it.
                        let region = d.region().unwrap_or('A') as u8;
                        (2, vec![MOTOR, 0, 0x20, 0, b'S', b'C', b'E', region])
                    }
                };
                self.interrupt(r.0, r.1, now);
            }
            0xff => self.interrupt(5, vec![self.status | 4, 0x40], now),
            _ => self.interrupt(2, vec![self.status], now),
        }
    }

    /// Track, index, and the time in the track and on the disc.
    fn place(&self, lba: u32) -> [u8; 8] {
        let Some(d) = &self.disc else { return [0; 8] };
        let (track, index, there) = match d.track_at(lba) {
            Some(t) if lba < t.start => (to_bcd(t.number), 0, t.start - lba),
            Some(t) => (to_bcd(t.number), 1, lba - t.start),
            None => (0xaa, 1, lba.saturating_sub(d.end())),
        };
        let (a, b) = (msf(there), msf(lba + LEAD));
        [track, index, a[0], a[1], a[2], b[0], b[1], b[2]]
    }

    // ---- sectors -----------------------------------------------------------

    fn sector(&mut self, at: u64, now: u64) {
        let Some(disc) = &self.disc else { return };
        if self.seeking {
            self.seeking = false;
            self.status &= !SEEK;
            match self.doing {
                Doing::Reading => self.status |= READ,
                Doing::Playing => self.status |= PLAY,
                _ => {
                    self.doing = Doing::Nothing;
                    let raw = disc.read(self.position);
                    let end = disc.end();
                    if self.position >= end + 4500 {
                        return self.interrupt(5, vec![self.status | ERROR | 4, 0x10], now);
                    }
                    self.keep_header(&raw);
                    self.last = self.position;
                    return self.interrupt(2, vec![self.status], now);
                }
            }
        }
        let disc = self.disc.as_ref().unwrap();
        let lba = self.position;
        if lba >= disc.end() {
            // The end of the disc.
            self.stop();
            self.interrupt(4, vec![self.status], now);
            return;
        }
        let raw = disc.read(lba);
        let audio = disc.track_at(lba).is_some_and(|t| t.audio);
        self.sector_at = at + self.sector_time();
        self.last = lba;
        self.position += 1;
        if self.doing == Doing::Playing {
            self.play(lba, &raw, audio, now);
        } else {
            self.read_sector(&raw, audio, now);
        }
    }

    fn keep_header(&mut self, raw: &Sector) {
        self.header_ok = raw[..12] == [0, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 0];
        self.header.copy_from_slice(&raw[12..20]);
    }

    fn play(&mut self, lba: u32, raw: &Sector, audio: bool, now: u64) {
        let place = self.place(lba);
        let track = place[0];
        if self.last_track != 0 && track != self.last_track && self.mode & 2 != 0 {
            self.stop();
            self.position = lba;
            return self.interrupt(4, vec![self.status], now);
        }
        self.last_track = track;
        if audio && !self.muted {
            for s in raw.as_chunks::<4>().0 {
                let s = (i16::from_le_bytes([s[0], s[1]]), i16::from_le_bytes([s[2], s[3]]));
                self.push_audio(s.0, s.1);
            }
        }
        if self.mode & 4 != 0 && place[7] & 15 == 0 {
            let time = if place[7] & 0x10 == 0 {
                [place[5], place[6], place[7]]
            } else {
                [place[2], place[3] | 0x80, place[4]]
            };
            self.interrupt(1, vec![self.status, track, place[1], time[0], time[1], time[2], 0, 0], now);
        }
    }

    fn read_sector(&mut self, raw: &Sector, audio: bool, now: u64) {
        self.keep_header(raw);
        if !audio && raw[15] == 2 {
            let (file, channel, submode) = (raw[16], raw[17], raw[18]);
            let is_sound = submode & 0x44 == 0x44;
            let ours = self.mode & 8 == 0 || (file, channel) == self.filter;
            if is_sound && self.mode & 0x40 != 0 && ours {
                if !self.muted && !self.adpcm_muted {
                    self.decode_xa(raw);
                }
                return;
            }
            if is_sound && self.mode & 8 != 0 {
                return;
            }
        }
        self.ready.clear();
        self.ready.extend(if self.mode & 0x20 != 0 {
            &raw[12..RAW]
        } else {
            let from = if raw[15] == 1 { 16 } else { 24 };
            &raw[from..from + 2048]
        });
        self.interrupt(1, vec![self.status], now);
    }

    // ---- sound -------------------------------------------------------------

    fn push_audio(&mut self, l: i16, r: i16) {
        let [ll, lr, rr, rl] = self.volume.map(|v| v as i32);
        let (l, r) = (l as i32, r as i32);
        let limit = |v: i32| (v >> 7).clamp(-0x8000, 0x7fff) as i16;
        // Nobody listens when the SPU is far behind.
        if self.audio.len() < 44_100 {
            self.audio.push_back((limit(l * ll + r * rl), limit(l * lr + r * rr)));
        }
    }

    fn decode_xa(&mut self, raw: &Sector) {
        let coding = raw[19];
        let stereo = coding & 3 == 1;
        let slow = coding >> 2 & 3 == 1;
        let bytes = coding >> 4 & 3 == 1;
        let mut out: [Vec<i16>; 2] = Default::default();
        for group in raw[24..24 + 18 * 128].as_chunks::<128>().0 {
            for unit in 0..if bytes { 4 } else { 8 } {
                let head = group[4 + unit];
                let shift = if head & 15 > 12 { 9 } else { head & 15 };
                let filter = (head >> 4 & 3) as usize;
                let (k0, k1) = ([0, 60, 115, 98][filter], [0, 0, -52, -55][filter]);
                let side = if stereo { unit & 1 } else { 0 };
                let history = &mut self.xa_history[side];
                for i in 0..28 {
                    let word = &group[16 + i * 4..];
                    let v = if bytes {
                        (word[unit] as i8 as i32) << 8
                    } else {
                        (((word[unit / 2] >> (unit % 2 * 4)) as i32) << 28 >> 28) << 12
                    };
                    let v = (v >> shift) + ((history[0] * k0 + history[1] * k1 + 32) >> 6);
                    let v = v.clamp(-0x8000, 0x7fff);
                    *history = [v, history[0]];
                    out[side].push(v as i16);
                }
            }
        }
        // 37.8 or 18.9 kHz, to 44.1 kHz: six samples in, seven (or fourteen) out.
        let step = if slow { 3 } else { 6 };
        let [left, right] = out;
        let right = if stereo { &right } else { &left };
        for (&l, &r) in left.iter().zip(right) {
            for (ring, v) in self.xa_ring.iter_mut().zip([l, r]) {
                *ring = [ring[1], ring[2], ring[3], v];
            }
            while self.xa_phase < 7 {
                let t = self.xa_phase as f32 / 7.0;
                let [l, r] = self.xa_ring.map(|p| curve(p, t));
                self.push_audio(l, r);
                self.xa_phase += step;
            }
            self.xa_phase -= 7;
        }
    }

    pub fn sync(&mut self, s: &mut Sync) {
        let mut doing = self.doing as u8;
        crate::fields!(
            s, self.bank, self.params, self.response, self.mask, self.flag, self.deliver_at, self.command,
            self.command_at, self.second, self.second_at, self.status, self.mode, self.filter, self.target,
            self.target_set, self.position, self.last, doing, self.seeking, self.sector_at, self.header, self.header_ok,
            self.ready, self.data, self.data_at, self.last_track, self.volume, self.volume_next, self.muted,
            self.adpcm_muted, self.xa_history, self.xa_ring, self.xa_phase, self.audio,
        );
        let mut waiting: Vec<_> = self.waiting.drain(..).collect();
        let mut n = waiting.len();
        s.field(&mut n);
        waiting.resize(n.min(64), (0, Vec::new()));
        for w in &mut waiting {
            s.field(w);
        }
        self.waiting = waiting.into();
        self.doing = [Doing::Nothing, Doing::Reading, Doing::Playing, Doing::Seeking][doing as usize & 3];
    }
}

/// A smooth curve through four samples, at `t` between the middle two.
fn curve(p: [i16; 4], t: f32) -> i16 {
    let [a, b, c, d] = p.map(f32::from);
    let v = b + 0.5 * t * (c - a + t * (2.0 * a - 5.0 * b + 4.0 * c - d + t * (3.0 * (b - c) + d - a)));
    v.clamp(-32768.0, 32767.0) as i16
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disc::image;

    /// Send a command, and wait for the interrupt it answers with.
    fn ask(cd: &mut Cdrom, now: &mut u64, command: u8, params: &[u8]) -> (u8, Vec<u8>) {
        cd.write(0, 0, *now);
        for &p in params {
            cd.write(2, p, *now);
        }
        cd.write(1, command, *now);
        wait(cd, now)
    }

    fn wait(cd: &mut Cdrom, now: &mut u64) -> (u8, Vec<u8>) {
        cd.write(0, 1, *now);
        cd.write(3, 0x1f, *now);
        while cd.flag & 7 == 0 {
            assert_ne!(cd.next(), NEVER, "nothing comes");
            *now = cd.next().max(*now);
            cd.run(*now);
        }
        (cd.flag & 7, cd.response.iter().copied().collect())
    }

    fn drive() -> Cdrom {
        Cdrom::new(Some(Disc::from_bytes(image(&[("A.TXT;1", b"hello")])).unwrap()))
    }

    #[test]
    fn answers_in_the_order_a_game_expects() {
        let (mut cd, mut now) = (drive(), 0);
        assert_eq!(ask(&mut cd, &mut now, 0x01, &[]), (3, vec![MOTOR]));
        assert_eq!(ask(&mut cd, &mut now, 0x1a, &[]).0, 3);
        assert_eq!(wait(&mut cd, &mut now), (2, b"\x02\0\x20\0SCEA".to_vec()));
        assert_eq!(ask(&mut cd, &mut now, 0x13, &[]), (3, vec![MOTOR, 1, 1]));
        assert_eq!(ask(&mut cd, &mut now, 0x02, &[0, 0x7a, 0]).0, 5);
        assert_eq!(ask(&mut cd, &mut now, 0x55, &[]), (5, vec![MOTOR | ERROR, 0x40]));
    }

    #[test]
    fn reads_sectors_one_after_another() {
        let (mut cd, mut now) = (drive(), 0);
        // The volume descriptor, sector 16, is at 00:02:16.
        ask(&mut cd, &mut now, 0x02, &[0, 2, 0x16]);
        ask(&mut cd, &mut now, 0x0e, &[0x80]);
        ask(&mut cd, &mut now, 0x06, &[]);
        assert_eq!(wait(&mut cd, &mut now), (1, vec![MOTOR | READ]));
        cd.write(0, 0, now);
        cd.write(3, 0x80, now);
        assert_eq!(cd.data_word().to_le_bytes(), *b"\x01CD0");
        let start = now;
        assert_eq!(wait(&mut cd, &mut now).0, 1);
        assert_eq!(now - start, SECOND / 150);
        assert_eq!(ask(&mut cd, &mut now, 0x09, &[]).0, 3);
        assert_eq!(wait(&mut cd, &mut now), (2, vec![MOTOR]));
        assert_eq!(cd.sector_at, NEVER);
    }

    #[test]
    fn a_seek_stops_at_its_target() {
        let (mut cd, mut now) = (drive(), 0);
        ask(&mut cd, &mut now, 0x0e, &[0x80]);
        ask(&mut cd, &mut now, 0x02, &[0, 2, 0x16]);
        assert_eq!(ask(&mut cd, &mut now, 0x15, &[]).0, 3);
        assert_eq!(wait(&mut cd, &mut now), (2, vec![MOTOR]));
        assert_eq!(ask(&mut cd, &mut now, 0x11, &[]).1[2..], [0, 0, 0x16, 0, 2, 0x16]);
        // The read that follows starts with that sector, not the next.
        ask(&mut cd, &mut now, 0x06, &[]);
        assert_eq!(wait(&mut cd, &mut now).0, 1);
        cd.write(0, 0, now);
        cd.write(3, 0x80, now);
        assert_eq!(cd.data_word().to_le_bytes(), *b"\x01CD0");
        assert_eq!(ask(&mut cd, &mut now, 0x11, &[]).1[2..], [0, 0, 0x16, 0, 2, 0x16]);
    }

    #[test]
    fn xa_sound_has_the_right_length() {
        let mut cd = drive();
        let mut raw = [0; RAW];
        raw[19] = 1; // Stereo, 37.8 kHz, 4 bits: 2016 samples for each side.
        cd.decode_xa(&raw);
        assert_eq!(cd.audio.len(), 2016 * 7 / 6);
        cd.audio.clear();
        raw[19] = 4; // Mono at 18.9 kHz: 4032 samples.
        cd.decode_xa(&raw);
        assert_eq!(cd.audio.len(), 4032 * 7 / 3);
    }

    #[test]
    fn without_a_disc_it_says_so() {
        let (mut cd, mut now) = (Cdrom::new(None), 0);
        assert_eq!(ask(&mut cd, &mut now, 0x1a, &[]).0, 3);
        assert_eq!(wait(&mut cd, &mut now).0, 5);
        assert_eq!(ask(&mut cd, &mut now, 0x06, &[]).0, 5);
    }
}
