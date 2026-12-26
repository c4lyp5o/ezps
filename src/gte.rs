//! The Geometry Transformation Engine: coprocessor 2, which rotates, projects
//! and lights vertices in fixed point. psx-spx, "Geometry Transformation
//! Engine", describes every command; the hardware's quirks are kept (the
//! division's table, the far colour bug of MVMVA, the flags).

use crate::state::Sync;

/// A matrix, row by row.
type Matrix = [[i16; 3]; 3];

#[derive(Clone, Default)]
pub struct Gte {
    /// V0, V1, V2.
    v: [[i16; 3]; 3],
    rgbc: u32,
    otz: u16,
    ir: [i16; 4],
    sxy: [(i16, i16); 3],
    sz: [u16; 4],
    rgb: [u32; 3],
    res1: u32,
    mac: [i32; 4],
    lzcs: u32,

    rt: Matrix,
    llm: Matrix,
    lcm: Matrix,
    tr: [i32; 3],
    bk: [i32; 3],
    fc: [i32; 3],
    ofx: i32,
    ofy: i32,
    h: u16,
    dqa: i16,
    dqb: i32,
    zsf3: i16,
    zsf4: i16,
    flag: u32,
}

/// Bits of FLAG that set its bit 31.
const ERRORS: u32 = 0x7f87_e000;

/// The reciprocal table the division starts from.
const UNR: [u8; 257] = {
    let mut t = [0; 257];
    let mut i = 0;
    while i < 257 {
        let v = (0x40000 / (i as i32 + 0x100) + 1) / 2 - 0x101;
        t[i] = if v < 0 { 0 } else { v as u8 };
        i += 1;
    }
    t
};

fn pair(lo: i16, hi: i16) -> u32 {
    lo as u16 as u32 | (hi as u16 as u32) << 16
}

fn set_pair(value: u32) -> (i16, i16) {
    (value as i16, (value >> 16) as i16)
}

fn matrix_read(m: &Matrix, i: usize) -> u32 {
    let at = |n: usize| m[n / 3][n % 3];
    if i == 4 { at(8) as i32 as u32 } else { pair(at(i * 2), at(i * 2 + 1)) }
}

fn matrix_write(m: &mut Matrix, i: usize, value: u32) {
    let (lo, hi) = set_pair(value);
    m[i * 2 / 3][i * 2 % 3] = lo;
    if i != 4 {
        m[(i * 2 + 1) / 3][(i * 2 + 1) % 3] = hi;
    }
}

impl Gte {
    /// Data register `n` (`mfc2`, `swc2`).
    pub fn data(&self, n: usize) -> u32 {
        match n {
            0 | 2 | 4 => pair(self.v[n / 2][0], self.v[n / 2][1]),
            1 | 3 | 5 => self.v[n / 2][2] as i32 as u32,
            6 => self.rgbc,
            7 => self.otz as u32,
            8..=11 => self.ir[n - 8] as i32 as u32,
            12..=14 => pair(self.sxy[n - 12].0, self.sxy[n - 12].1),
            15 => pair(self.sxy[2].0, self.sxy[2].1),
            16..=19 => self.sz[n - 16] as u32,
            20..=22 => self.rgb[n - 20],
            23 => self.res1,
            24..=27 => self.mac[n - 24] as u32,
            28 | 29 => {
                let c = |i: usize| (self.ir[i] >> 7).clamp(0, 31) as u32;
                c(1) | c(2) << 5 | c(3) << 10
            }
            30 => self.lzcs,
            _ => {
                let v = self.lzcs;
                if v >> 31 != 0 { v.leading_ones() } else { v.leading_zeros() }
            }
        }
    }

    pub fn set_data(&mut self, n: usize, value: u32) {
        match n {
            0 | 2 | 4 => (self.v[n / 2][0], self.v[n / 2][1]) = set_pair(value),
            1 | 3 | 5 => self.v[n / 2][2] = value as i16,
            6 => self.rgbc = value,
            7 => self.otz = value as u16,
            8..=11 => self.ir[n - 8] = value as i16,
            12..=14 => self.sxy[n - 12] = set_pair(value),
            15 => self.push_sxy(set_pair(value)),
            16..=19 => self.sz[n - 16] = value as u16,
            20..=22 => self.rgb[n - 20] = value,
            23 => self.res1 = value,
            24..=27 => self.mac[n - 24] = value as i32,
            28 => {
                for i in 0..3 {
                    self.ir[i + 1] = ((value >> (i * 5) & 31) << 7) as i16;
                }
            }
            30 => self.lzcs = value,
            _ => {}
        }
    }

    /// Control register `n` (`cfc2`).
    pub fn control(&self, n: usize) -> u32 {
        match n {
            0..=4 => matrix_read(&self.rt, n),
            5..=7 => self.tr[n - 5] as u32,
            8..=12 => matrix_read(&self.llm, n - 8),
            13..=15 => self.bk[n - 13] as u32,
            16..=20 => matrix_read(&self.lcm, n - 16),
            21..=23 => self.fc[n - 21] as u32,
            24 => self.ofx as u32,
            25 => self.ofy as u32,
            26 => self.h as i16 as i32 as u32, // The hardware extends its sign.
            27 => self.dqa as i32 as u32,
            28 => self.dqb as u32,
            29 => self.zsf3 as i32 as u32,
            30 => self.zsf4 as i32 as u32,
            _ => self.flag,
        }
    }

    pub fn set_control(&mut self, n: usize, value: u32) {
        match n {
            0..=4 => matrix_write(&mut self.rt, n, value),
            5..=7 => self.tr[n - 5] = value as i32,
            8..=12 => matrix_write(&mut self.llm, n - 8, value),
            13..=15 => self.bk[n - 13] = value as i32,
            16..=20 => matrix_write(&mut self.lcm, n - 16, value),
            21..=23 => self.fc[n - 21] = value as i32,
            24 => self.ofx = value as i32,
            25 => self.ofy = value as i32,
            26 => self.h = value as u16,
            27 => self.dqa = value as i16,
            28 => self.dqb = value as i32,
            29 => self.zsf3 = value as i16,
            30 => self.zsf4 = value as i16,
            _ => self.flag = value & 0x7fff_f000 | ((value & ERRORS != 0) as u32) << 31,
        }
    }

    // ---- results and their limits ------------------------------------------

    fn push_sxy(&mut self, p: (i16, i16)) {
        self.sxy = [self.sxy[1], self.sxy[2], p];
    }

    /// Note a sum that left MAC1-3's 44 bits, and cut it to them.
    #[inline(always)]
    fn sum44(&mut self, i: usize, v: i64) -> i64 {
        if v >= 1 << 43 {
            self.flag |= 1 << (31 - i);
        } else if v < -(1 << 43) {
            self.flag |= 1 << (28 - i);
        }
        v << 20 >> 20
    }

    #[inline(always)]
    fn set_ir(&mut self, i: usize, v: i32, lm: bool) {
        let low = if lm { 0 } else { -0x8000 };
        if v < low || v > 0x7fff {
            self.flag |= 1 << (25 - i);
        }
        self.ir[i] = v.clamp(low, 0x7fff) as i16;
    }

    /// MAC`i` and IR`i` from a sum that is already in 44 bits.
    #[inline(always)]
    fn set_mac_ir(&mut self, i: usize, v: i64, sf: u32, lm: bool) {
        self.mac[i] = (v >> sf) as i32;
        self.set_ir(i, self.mac[i], lm);
    }

    #[inline(always)]
    fn set_mac0(&mut self, v: i64) -> i64 {
        if v > i32::MAX as i64 {
            self.flag |= 1 << 16;
        } else if v < i32::MIN as i64 {
            self.flag |= 1 << 15;
        }
        self.mac[0] = v as i32;
        v
    }

    fn limit_z(&mut self, v: i64) -> u16 {
        if !(0..=0xffff).contains(&v) {
            self.flag |= 1 << 18;
        }
        v.clamp(0, 0xffff) as u16
    }

    fn push_z(&mut self, v: i64) {
        let z = self.limit_z(v);
        self.sz = [self.sz[1], self.sz[2], self.sz[3], z];
    }

    /// MAC1-3 as a colour, into the colour queue.
    fn push_rgb(&mut self) {
        let mut c = self.rgbc & 0xff00_0000;
        for i in 0..3 {
            let v = self.mac[i + 1] >> 4;
            if !(0..=0xff).contains(&v) {
                self.flag |= 1 << (21 - i);
            }
            c |= (v.clamp(0, 0xff) as u32) << (i * 8);
        }
        self.rgb = [self.rgb[1], self.rgb[2], c];
    }

    // ---- the steps commands are made of -------------------------------------

    /// `t * 1000h + m * v`, into MAC1-3 and IR1-3.
    #[inline(always)]
    fn transform(&mut self, m: &Matrix, v: [i16; 3], t: [i32; 3], sf: u32, lm: bool) {
        for i in 0..3 {
            let mut sum = (t[i] as i64) << 12;
            for k in 0..3 {
                sum = self.sum44(i + 1, sum + m[i][k] as i64 * v[k] as i64);
            }
            self.set_mac_ir(i + 1, sum, sf, lm);
        }
    }

    fn ir_vector(&self) -> [i16; 3] {
        [self.ir[1], self.ir[2], self.ir[3]]
    }

    fn colour(&self, c: u32, i: usize) -> i64 {
        (c >> (i * 8) & 0xff) as i64
    }

    /// The perspective division, as the hardware does it.
    fn divide(&mut self) -> i64 {
        let (h, z) = (self.h as u32, self.sz[3] as u32);
        if h >= z * 2 {
            self.flag |= 1 << 17;
            return 0x1ffff;
        }
        let shift = (z as u16).leading_zeros();
        let n = (h as u64) << shift;
        let d = z << shift;
        let u = UNR[((d - 0x7fc0) >> 7) as usize] as i32 + 0x101;
        let d = (0x200_0080 - d as i32 * u) >> 8;
        let d = (0x80 + d * u) >> 8;
        ((n * d as u64 + 0x8000) >> 16).min(0x1ffff) as i64
    }

    fn project(&mut self, v: [i16; 3], sf: u32, lm: bool, last: bool) {
        let (rt, tr) = (self.rt, self.tr);
        let mut z = 0;
        for i in 0..3 {
            let mut sum = (tr[i] as i64) << 12;
            for k in 0..3 {
                sum = self.sum44(i + 1, sum + rt[i][k] as i64 * v[k] as i64);
            }
            self.mac[i + 1] = (sum >> sf) as i32;
            z = sum;
        }
        self.set_ir(1, self.mac[1], lm);
        self.set_ir(2, self.mac[2], lm);
        // IR3's flag looks at the value as if sf were set and lm were not.
        let whole = (z >> 12) as i32;
        if !(-0x8000..=0x7fff).contains(&whole) {
            self.flag |= 1 << 22;
        }
        self.ir[3] = self.mac[3].clamp(if lm { 0 } else { -0x8000 }, 0x7fff) as i16;
        self.push_z(z >> 12);

        let n = self.divide();
        let x = self.set_mac0(n * self.ir[1] as i64 + self.ofx as i64) >> 16;
        let y = self.set_mac0(n * self.ir[2] as i64 + self.ofy as i64) >> 16;
        if !(-0x400..=0x3ff).contains(&x) {
            self.flag |= 1 << 14;
        }
        if !(-0x400..=0x3ff).contains(&y) {
            self.flag |= 1 << 13;
        }
        self.push_sxy((x.clamp(-0x400, 0x3ff) as i16, y.clamp(-0x400, 0x3ff) as i16));
        if last {
            let depth = self.set_mac0(n * self.dqa as i64 + self.dqb as i64) >> 12;
            if !(0..=0x1000).contains(&depth) {
                self.flag |= 1 << 12;
            }
            self.ir[0] = depth.clamp(0, 0x1000) as i16;
        }
    }

    /// `from + (far colour - from) * IR0`, into MAC and IR.
    fn fade(&mut self, from: [i64; 3], sf: u32, lm: bool) {
        for (i, from) in from.into_iter().enumerate() {
            let d = self.sum44(i + 1, ((self.fc[i] as i64) << 12) - from);
            self.set_ir(i + 1, (d >> sf) as i32, false);
            let v = self.sum44(i + 1, self.ir[i + 1] as i64 * self.ir[0] as i64 + from);
            self.set_mac_ir(i + 1, v, sf, lm);
        }
    }

    /// The colour times IR, with `<< 4` as the formulas have it.
    fn lit(&self) -> [i64; 3] {
        std::array::from_fn(|i| (self.colour(self.rgbc, i) * self.ir[i + 1] as i64) << 4)
    }

    fn light(&mut self, v: [i16; 3], sf: u32, lm: bool) {
        let llm = self.llm;
        self.transform(&llm, v, [0; 3], sf, lm);
        self.background(sf, lm);
    }

    fn background(&mut self, sf: u32, lm: bool) {
        let (lcm, bk) = (self.lcm, self.bk);
        self.transform(&lcm, self.ir_vector(), bk, sf, lm);
    }

    fn shade(&mut self, sf: u32, lm: bool) {
        let lit = self.lit();
        for (i, v) in lit.into_iter().enumerate() {
            let v = self.sum44(i + 1, v);
            self.set_mac_ir(i + 1, v, sf, lm);
        }
    }

    fn mvmva(&mut self, op: u32, sf: u32, lm: bool) {
        let m = match op >> 17 & 3 {
            0 => self.rt,
            1 => self.llm,
            2 => self.lcm,
            _ => {
                let r = ((self.rgbc & 0xff) << 4) as i16;
                [[-r, r, self.ir[0]], [self.rt[0][2]; 3], [self.rt[1][1]; 3]]
            }
        };
        let v = match op >> 15 & 3 {
            3 => self.ir_vector(),
            n => self.v[n as usize],
        };
        match op >> 13 & 3 {
            0 => self.transform(&m, v, self.tr, sf, lm),
            1 => self.transform(&m, v, self.bk, sf, lm),
            2 => {
                // The far colour goes into a sum that is then thrown away,
                // but its flags stay.
                for i in 0..3 {
                    let first = ((self.fc[i] as i64) << 12) + m[i][0] as i64 * v[0] as i64;
                    let first = self.sum44(i + 1, first);
                    self.set_ir(i + 1, (first >> sf) as i32, false);
                    let sum = self.sum44(i + 1, m[i][1] as i64 * v[1] as i64);
                    let sum = self.sum44(i + 1, sum + m[i][2] as i64 * v[2] as i64);
                    self.set_mac_ir(i + 1, sum, sf, lm);
                }
            }
            _ => self.transform(&m, v, [0; 3], sf, lm),
        }
    }

    /// Run a command. Returns how many cycles it keeps the GTE busy.
    pub fn command(&mut self, op: u32) -> u32 {
        let sf = (op >> 19 & 1) * 12;
        let lm = op >> 10 & 1 != 0;
        self.flag = 0;
        let cycles = match op & 0x3f {
            0x01 => {
                self.project(self.v[0], sf, lm, true);
                15
            }
            0x06 => {
                let [(x0, y0), (x1, y1), (x2, y2)] = self.sxy.map(|(x, y)| (x as i64, y as i64));
                self.set_mac0(x0 * y1 + x1 * y2 + x2 * y0 - x0 * y2 - x1 * y0 - x2 * y1);
                8
            }
            0x0c => {
                let d = [self.rt[0][0] as i64, self.rt[1][1] as i64, self.rt[2][2] as i64];
                let [a, b, c] = self.ir_vector().map(|v| v as i64);
                self.set_mac_ir(1, c * d[1] - b * d[2], sf, lm);
                self.set_mac_ir(2, a * d[2] - c * d[0], sf, lm);
                self.set_mac_ir(3, b * d[0] - a * d[1], sf, lm);
                6
            }
            0x10 => {
                let c = self.rgbc;
                self.fade(std::array::from_fn(|i| self.colour(c, i) << 16), sf, lm);
                self.push_rgb();
                8
            }
            0x11 => {
                self.fade(self.ir_vector().map(|v| (v as i64) << 12), sf, lm);
                self.push_rgb();
                8
            }
            0x12 => {
                self.mvmva(op, sf, lm);
                8
            }
            0x13 => {
                self.light(self.v[0], sf, lm);
                self.fade(self.lit(), sf, lm);
                self.push_rgb();
                19
            }
            0x14 => {
                self.background(sf, lm);
                self.fade(self.lit(), sf, lm);
                self.push_rgb();
                13
            }
            0x16 => {
                for i in 0..3 {
                    self.light(self.v[i], sf, lm);
                    self.fade(self.lit(), sf, lm);
                    self.push_rgb();
                }
                44
            }
            0x1b => {
                self.light(self.v[0], sf, lm);
                self.shade(sf, lm);
                self.push_rgb();
                17
            }
            0x1c => {
                self.background(sf, lm);
                self.shade(sf, lm);
                self.push_rgb();
                11
            }
            0x1e => {
                self.light(self.v[0], sf, lm);
                self.push_rgb();
                14
            }
            0x20 => {
                for i in 0..3 {
                    self.light(self.v[i], sf, lm);
                    self.push_rgb();
                }
                30
            }
            0x28 => {
                for i in 1..4 {
                    self.set_mac_ir(i, self.ir[i] as i64 * self.ir[i] as i64, sf, lm);
                }
                5
            }
            0x29 => {
                self.fade(self.lit(), sf, lm);
                self.push_rgb();
                8
            }
            0x2a => {
                for _ in 0..3 {
                    let c = self.rgb[0];
                    self.fade(std::array::from_fn(|i| self.colour(c, i) << 16), sf, lm);
                    self.push_rgb();
                }
                17
            }
            0x2d => {
                let sum = self.sz[1] as i64 + self.sz[2] as i64 + self.sz[3] as i64;
                let v = self.set_mac0(self.zsf3 as i64 * sum);
                self.otz = self.limit_z(v >> 12);
                5
            }
            0x2e => {
                let sum: i64 = self.sz.iter().map(|&z| z as i64).sum();
                let v = self.set_mac0(self.zsf4 as i64 * sum);
                self.otz = self.limit_z(v >> 12);
                6
            }
            0x30 => {
                for i in 0..3 {
                    self.project(self.v[i], sf, lm, i == 2);
                }
                23
            }
            0x3d => {
                for i in 1..4 {
                    self.set_mac_ir(i, self.ir[i] as i64 * self.ir[0] as i64, sf, lm);
                }
                self.push_rgb();
                5
            }
            0x3e => {
                for i in 1..4 {
                    let v = ((self.mac[i] as i64) << sf) + self.ir[i] as i64 * self.ir[0] as i64;
                    let v = self.sum44(i, v);
                    self.set_mac_ir(i, v, sf, lm);
                }
                self.push_rgb();
                5
            }
            0x3f => {
                for i in 0..3 {
                    self.light(self.v[i], sf, lm);
                    self.shade(sf, lm);
                    self.push_rgb();
                }
                39
            }
            _ => 1,
        };
        if self.flag & ERRORS != 0 {
            self.flag |= 1 << 31;
        }
        cycles
    }

    pub fn sync(&mut self, s: &mut Sync) {
        crate::fields!(
            s, self.v, self.rgbc, self.otz, self.ir, self.sxy, self.sz, self.rgb, self.res1, self.mac, self.lzcs,
            self.rt, self.llm, self.lcm, self.tr, self.bk, self.fc, self.ofx, self.ofy, self.h, self.dqa, self.dqb,
            self.zsf3, self.zsf4, self.flag,
        );
    }
}
