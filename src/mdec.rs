//! The movie decoder: run-length codes in, blocks of pixels out.

use std::collections::VecDeque;

use crate::state::Sync;

/// Where the codes of a block go: `ORDER[k]` is the place of code `k`.
const ORDER: [u8; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21,
    28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54,
    47, 55, 62, 63,
];

/// How long a block takes.
const BLOCK_CYCLES: u32 = 448;

type Block = [i32; 64];

#[derive(Clone)]
pub struct Mdec {
    command: u32,
    /// Words that the command still waits for.
    remaining: u32,
    input: VecDeque<u16>,
    output: VecDeque<u32>,
    /// How many words of the square in `output` were read.
    taken: usize,
    luma: [u8; 64],
    chroma: [u8; 64],
    scale: [i16; 64],
    /// The blocks of the picture square being decoded, and which one is next.
    blocks: [Block; 6],
    current: usize,
    /// Within a block: the place of the last code, 64 for before the first.
    k: usize,
    q: i32,
    pub dma_in: bool,
    pub dma_out: bool,
    /// Work not yet paid for.
    pub work: u32,
}

impl Default for Mdec {
    fn default() -> Self {
        Self {
            command: 0,
            remaining: 0,
            input: VecDeque::new(),
            output: VecDeque::new(),
            taken: 0,
            luma: [0; 64],
            chroma: [0; 64],
            scale: [0; 64],
            blocks: [[0; 64]; 6],
            current: 0,
            k: 64,
            q: 0,
            dma_in: false,
            dma_out: false,
            work: 0,
        }
    }
}

impl Mdec {
    pub fn status(&self) -> u32 {
        let block = if self.command >> 28 & 1 == 0 { 4 } else { (self.current + 4) % 6 };
        (self.output.is_empty() as u32) << 31
            | (!self.wants_input() as u32) << 30
            | (self.busy() as u32) << 29
            | ((self.dma_in && self.wants_input()) as u32) << 28
            | ((self.dma_out && !self.output.is_empty()) as u32) << 27
            | (self.command >> 25 & 15) << 23
            | (block as u32) << 16
            | self.remaining.wrapping_sub(1) & 0xffff
    }

    fn busy(&self) -> bool {
        self.remaining > 0 || !self.output.is_empty()
    }

    pub fn control(&mut self, v: u32) {
        if v >> 31 != 0 {
            let tables = (self.luma, self.chroma, self.scale);
            *self = Self::default();
            (self.luma, self.chroma, self.scale) = tables;
        }
        self.dma_in = v >> 30 & 1 != 0;
        self.dma_out = v >> 29 & 1 != 0;
    }

    /// Room for more codes: it does not run ahead of whoever takes the pixels.
    pub fn wants_input(&self) -> bool {
        self.output.is_empty() && self.input.len() < 64
    }

    pub fn has_output(&self) -> bool {
        !self.output.is_empty()
    }

    pub fn write(&mut self, v: u32) {
        if self.remaining == 0 {
            self.command = v;
            self.input.clear();
            self.remaining = match v >> 29 {
                1 => v & 0xffff,
                2 => 16 + (v & 1) * 16,
                3 => 32,
                _ => 0,
            };
            self.current = 0;
            self.k = 64;
            return;
        }
        self.remaining -= 1;
        self.input.extend([v as u16, (v >> 16) as u16]);
        match self.command >> 29 {
            1 => self.decode(),
            _ if self.remaining > 0 => {}
            2 => {
                let bytes: Vec<u8> = self.input.drain(..).flat_map(u16::to_le_bytes).collect();
                self.luma.copy_from_slice(&bytes[..64]);
                if bytes.len() > 64 {
                    self.chroma.copy_from_slice(&bytes[64..128]);
                }
            }
            _ => {
                for (to, v) in self.scale.iter_mut().zip(self.input.drain(..)) {
                    *to = v as i16;
                }
            }
        }
    }

    /// A word for the DMA, which gets coloured squares row by row.
    pub fn read(&mut self) -> u32 {
        self.taken += 1;
        self.next_word(0)
    }

    /// A word for the processor. It gets the four blocks of a coloured
    /// square one after another.
    pub fn read_direct(&mut self) -> u32 {
        // Words in a row of one block.
        let row = match self.command >> 27 & 3 {
            2 => 6,
            3 => 4,
            _ => return self.read(),
        };
        let i = self.taken;
        self.taken += 1;
        let (block, y, x) = (i / (8 * row), i / row % 8, i % row);
        let at = (block / 2 * 8 + y) * 2 * row + block % 2 * row + x;
        // Nothing leaves the queue before the square is done.
        if self.taken < 32 * row {
            return self.output.get(at).copied().unwrap_or(0);
        }
        let v = self.output.get(at).copied().unwrap_or(0);
        self.output.clear();
        self.next_word(v)
    }

    fn next_word(&mut self, otherwise: u32) -> u32 {
        let v = self.output.pop_front().unwrap_or(otherwise);
        if self.output.is_empty() {
            self.taken = 0;
            self.decode();
        }
        v
    }

    /// Decode what came in, until there are pixels or nothing is left.
    fn decode(&mut self) {
        while self.output.is_empty()
            && let Some(n) = self.input.pop_front()
        {
            let colour = self.command >> 28 & 1 != 0;
            let table = if colour && self.current < 2 { &self.chroma } else { &self.luma };
            let value = (n as i32) << 22 >> 22;
            let block = &mut self.blocks[self.current];
            let v;
            if self.k == 64 {
                if n == 0xfe00 {
                    continue;
                }
                *block = [0; 64];
                self.k = 0;
                self.q = (n >> 10) as i32;
                v = if self.q == 0 { value * 32 } else { value * table[0] as i32 * 16 };
            } else {
                self.k += (n >> 10) as usize + 1;
                if self.k < 64 {
                    v = if self.q == 0 { value * 32 } else { value * table[self.k] as i32 * self.q * 2 };
                } else {
                    v = 0;
                }
            }
            if self.k < 64 {
                let at = if self.q == 0 { self.k } else { ORDER[self.k] as usize };
                block[at] = v.clamp(-0x4000, 0x3fff);
            }
            if self.k >= 63 {
                self.k = 64;
                transform(&mut self.blocks[self.current], &self.scale);
                self.work += BLOCK_CYCLES;
                self.current += 1;
                if !colour {
                    self.current = 0;
                    self.put_grey();
                } else if self.current == 6 {
                    self.current = 0;
                    self.put_colour();
                }
            }
        }
    }

    fn put_grey(&mut self) {
        let flip = if self.command >> 26 & 1 != 0 { 0 } else { 0x80 };
        let bytes = self.blocks[0].map(|v| (v.clamp(-128, 127) as u8) ^ flip);
        if self.command >> 27 & 1 != 0 {
            self.output.extend(bytes.as_chunks().0.iter().map(|b| u32::from_le_bytes(*b)));
        } else {
            let nibbles = |b: &[u8; 8]| b.iter().enumerate().fold(0, |v, (i, b)| v | (*b as u32 >> 4) << (i * 4));
            self.output.extend(bytes.as_chunks().0.iter().map(nibbles));
        }
    }

    fn put_colour(&mut self) {
        let flip = if self.command >> 26 & 1 != 0 { 0 } else { 0x80 };
        let mut pixels = [[0u8; 3]; 256];
        for (i, p) in pixels.iter_mut().enumerate() {
            let (x, y) = (i % 16, i / 16);
            let half = y / 2 * 8 + x / 2;
            let (cr, cb) = (self.blocks[0][half], self.blocks[1][half]);
            let luma = self.blocks[2 + y / 8 * 2 + x / 8][y % 8 * 8 + x % 8];
            let r = (359 * cr + 0x80) >> 8;
            let g = (((-88 * cb) & !0x1f) + ((-183 * cr) & !0x07) + 0x80) >> 8;
            let b = (454 * cb + 0x80) >> 8;
            *p = [r, g, b].map(|c| ((luma + c) << 23 >> 23).clamp(-128, 127) as u8 ^ flip);
        }
        if self.command >> 27 & 1 != 0 {
            let top = ((self.command >> 25 & 1) as u16) << 15;
            let five = |v: u8| ((v as u16 + 4) >> 3).min(31);
            let half = |p: &[u8; 3]| (five(p[0]) | five(p[1]) << 5 | five(p[2]) << 10 | top) as u32;
            self.output.extend(pixels.as_chunks::<2>().0.iter().map(|[a, b]| half(a) | half(b) << 16));
        } else {
            self.output.extend(pixels.as_flattened().as_chunks().0.iter().map(|b| u32::from_le_bytes(*b)));
        }
    }

    pub fn sync(&mut self, s: &mut Sync) {
        crate::fields!(
            s, self.command, self.remaining, self.input, self.output, self.taken, self.luma, self.chroma, self.scale, self.blocks,
            self.current, self.k, self.q, self.dma_in, self.dma_out, self.work,
        );
        if self.current > 5 || self.k > 64 {
            s.fail("the state's movie decoder is broken");
            (self.current, self.k) = (0, 64);
        }
    }
}

/// The inverse cosine transform, with the matrix the game sent. Codes come
/// with four bits after the point, and each pass rounds as the chip does.
fn transform(block: &mut Block, scale: &[i16; 64]) {
    let mut half = [0i32; 64];
    for x in 0..8 {
        for y in 0..8 {
            let sum: i32 = (0..8).map(|u| block[u * 8 + x] * (scale[u * 8 + y] as i32 >> 3)).sum();
            half[y * 8 + x] = ((sum + 0x4000) >> 15) as i16 as i32;
        }
    }
    for x in 0..8 {
        for y in 0..8 {
            let sum: i32 = (0..8).map(|u| half[y * 8 + u] * (scale[u * 8 + x] as i32 >> 3)).sum();
            block[y * 8 + x] = (((sum + 0x4000) >> 15) << 23 >> 23).clamp(-128, 127);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_order_is_a_zigzag() {
        let mut seen = [false; 64];
        for (k, at) in ORDER.iter().enumerate() {
            assert!(!std::mem::replace(&mut seen[*at as usize], true));
            if k > 0 {
                let (a, b) = (ORDER[k - 1], *at);
                let (dx, dy) = ((a % 8).abs_diff(b % 8), (a / 8).abs_diff(b / 8));
                assert!(dx <= 1 && dy <= 1);
            }
        }
    }

    #[test]
    fn a_flat_block_is_one_grey() {
        let mut m = Mdec::default();
        m.write(2 << 29);
        for _ in 0..16 {
            m.write(0x0202_0202);
        }
        m.write(3 << 29);
        // The matrix's first row is flat; the rest does not matter here.
        for i in 0..32 {
            m.write(if i < 4 { 0x5a82_5a82 } else { 0 });
        }
        m.write(1 << 29 | 1 << 27 | 1);
        m.write(0xfe00 << 16 | 1 << 10 | 0x100);
        // 100h * 2 / 8 is 40h, over the middle.
        let out: Vec<u32> = std::iter::from_fn(|| m.has_output().then(|| m.read())).collect();
        assert_eq!(out, [0xc0c0_c0c0; 16]);
    }
}
