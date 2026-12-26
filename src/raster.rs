//! Drawing into video memory: triangles, rectangles and lines, as the GPU's
//! own rasteriser steps them (fill rules, fixed-point steps, dither, blend).

/// Video memory: 1024 by 512 pixels of 15-bit colour and a mask bit.
pub const VRAM_W: usize = 1024;
pub const VRAM_H: usize = 512;
pub type Vram = [u16; VRAM_W * VRAM_H];

#[derive(Clone, Copy, Default, Debug)]
pub struct Vertex {
    pub x: i32,
    pub y: i32,
    pub c: [i32; 3],
    pub u: i32,
    pub v: i32,
}

/// What a texture is read with.
#[derive(Clone)]
pub struct Texture {
    /// 0: 4 bits, 1: 8 bits, 2: 15 bits.
    pub depth: u32,
    pub base_x: usize,
    pub base_y: usize,
    /// The window: `u & and.0 | or.0`.
    pub and: (u8, u8),
    pub or: (u8, u8),
    /// The palette, as the GPU's own small cache holds it.
    pub clut: [u16; 256],
}

/// How to draw: the settings of the GPU and of one command.
pub struct Pen<'a> {
    pub vram: &'a mut Vram,
    pub texture: &'a Texture,
    /// First and last pixel that may be drawn.
    pub min: (i32, i32),
    pub max: (i32, i32),
    pub textured: bool,
    /// The texture as it is, without the colour.
    pub raw: bool,
    pub semi: bool,
    /// How a half-transparent pixel mixes, 0-3.
    pub blend: u32,
    pub dither: bool,
    pub set_mask: bool,
    pub check_mask: bool,
    /// Lines with this parity are on the screen now and stay as they are.
    pub skip: Option<i32>,
}

const DITHER: [[i32; 4]; 4] = [[-4, 0, -3, 1], [2, -2, 3, -1], [-3, 1, -4, 0], [3, -1, 2, -2]];

/// Mix `front` over `back`, both 15-bit, per channel.
#[inline(always)]
fn mix(back: u16, front: u16, mode: u32) -> u16 {
    let (b, f) = (back as u32 & 0x7fff, front as u32 & 0x7fff);
    let v = match mode {
        0 => (b + f - ((b ^ f) & 0x0421)) >> 1,
        1 | 3 => {
            let f = if mode == 3 { f >> 2 & 0x1ce7 } else { f };
            let sum = b + f;
            let carry = (sum ^ b ^ f) & 0x8420;
            // This may go below 0, and the last step brings it back.
            let sum = sum.wrapping_sub(carry);
            sum | (carry - (carry >> 5))
        }
        _ => {
            let mut out = 0;
            let mut shift = 0;
            while shift < 15 {
                out |= (b >> shift & 31).saturating_sub(f >> shift & 31) << shift;
                shift += 5;
            }
            out
        }
    };
    v as u16 & 0x7fff
}

/// A gradient: a value at the pixel (0, 0) and its steps, in 1/2^24.
#[derive(Clone, Copy, Default)]
struct Slope {
    at: u32,
    dx: u32,
    dy: u32,
}

impl Slope {
    fn at(&self, x: i32, y: i32) -> u32 {
        self.at.wrapping_add(self.dx.wrapping_mul(x as u32)).wrapping_add(self.dy.wrapping_mul(y as u32))
    }
}

/// Twice the area of a triangle, below 0 for one the other way round. 0 is
/// also the answer for one so large that the GPU leaves it out.
pub fn area(v: &[Vertex; 3]) -> i64 {
    let size = |p: [i32; 3]| p.iter().max().unwrap() - p.iter().min().unwrap();
    if size(v.map(|v| v.x)) >= 1024 || size(v.map(|v| v.y)) >= 512 {
        return 0;
    }
    let [a, b, c] = v.map(|v| (v.x as i64, v.y as i64));
    (b.0 - a.0) * (c.1 - b.1) - (c.0 - b.0) * (b.1 - a.1)
}

impl Pen<'_> {
    #[inline(always)]
    fn texel<const DEPTH: u32>(&self, u: u32, v: u32) -> u16 {
        let t = self.texture;
        let u = (u as u8 & t.and.0 | t.or.0) as usize;
        let y = (t.base_y + (v as u8 & t.and.1 | t.or.1) as usize) & (VRAM_H - 1);
        let at = |x: usize| self.vram[y * VRAM_W + ((t.base_x + x) & (VRAM_W - 1))];
        match DEPTH {
            0 => t.clut[(at(u >> 2) >> ((u & 3) * 4) & 15) as usize],
            1 => t.clut[(at(u >> 1) >> ((u & 1) * 8) & 255) as usize],
            _ => at(u),
        }
    }

    #[inline(always)]
    fn plot<const TEXTURED: bool, const PLAIN: bool>(&mut self, at: usize, colour: u16) {
        if PLAIN {
            self.vram[at] = colour | (self.set_mask as u16) << 15;
            return;
        }
        let back = self.vram[at];
        if self.check_mask && back & 0x8000 != 0 {
            return;
        }
        // With a texture, only the texels with their top bit are transparent.
        let mut out = colour;
        if self.semi && (!TEXTURED || colour & 0x8000 != 0) {
            out = mix(back, colour, self.blend) | colour & 0x8000;
        }
        self.vram[at] = out | (self.set_mask as u16) << 15;
    }

    /// The pixels from `x0` up to `x1` of line `y`. `s` is red, green, blue,
    /// u and v. `DEPTH` 3 is without a texture.
    #[inline(always)]
    fn span<const DEPTH: u32, const RAW: bool, const PLAIN: bool>(&mut self, y: i32, x0: i32, x1: i32, s: &[Slope; 5]) {
        if self.skip == Some(y & 1) {
            return;
        }
        let x0 = x0.max(self.min.0);
        let x1 = x1.min(self.max.0 + 1);
        if x0 >= x1 {
            return;
        }
        let mut now = [0u32; 5];
        for (now, s) in now.iter_mut().zip(s) {
            *now = s.at(x0, y);
        }
        let line = (y as usize & (VRAM_H - 1)) * VRAM_W;
        let dither = if self.dither { DITHER[y as usize & 3] } else { [0; 4] };
        // One colour all over.
        if DEPTH == 3 && PLAIN && !self.dither && s[..3].iter().all(|s| s.dx == 0) {
            let c = |i: usize| (now[i] >> 27) as u16;
            let colour = c(0) | c(1) << 5 | c(2) << 10 | (self.set_mask as u16) << 15;
            self.vram[line + x0 as usize..line + x1 as usize].fill(colour);
            return;
        }
        for x in x0..x1 {
            let d = dither[x as usize & 3];
            let light = |i: usize| (now[i] >> 24) as i32;
            let colour = if DEPTH == 3 {
                let c = |i: usize| ((light(i) + d).clamp(0, 255) >> 3) as u16;
                Some(c(0) | c(1) << 5 | c(2) << 10)
            } else {
                match self.texel::<DEPTH>(now[3] >> 24, now[4] >> 24) {
                    0 => None,
                    t if RAW => Some(t),
                    t => {
                        let c = |i: usize| {
                            let v = ((t >> (i * 5) & 31) as i32 * light(i)) >> 4;
                            ((v + d).clamp(0, 255) >> 3) as u16
                        };
                        Some(c(0) | c(1) << 5 | c(2) << 10 | t & 0x8000)
                    }
                }
            };
            if let Some(colour) = colour {
                let at = line + x as usize;
                if DEPTH == 3 { self.plot::<false, PLAIN>(at, colour) } else { self.plot::<true, PLAIN>(at, colour) }
            }
            // Only what this kind of span reads.
            let used = if DEPTH == 3 { 0..3 } else if RAW { 3..5 } else { 0..5 };
            for i in used {
                now[i] = now[i].wrapping_add(s[i].dx);
            }
        }
    }

    fn any_span(&mut self, y: i32, x0: i32, x1: i32, s: &[Slope; 5]) {
        if self.semi || self.check_mask {
            self.kind_of_span::<false>(y, x0, x1, s);
        } else {
            self.kind_of_span::<true>(y, x0, x1, s);
        }
    }

    fn kind_of_span<const PLAIN: bool>(&mut self, y: i32, x0: i32, x1: i32, s: &[Slope; 5]) {
        match (self.textured, self.texture.depth, self.raw) {
            (false, ..) => self.span::<3, true, PLAIN>(y, x0, x1, s),
            (true, 0, false) => self.span::<0, false, PLAIN>(y, x0, x1, s),
            (true, 0, true) => self.span::<0, true, PLAIN>(y, x0, x1, s),
            (true, 1, false) => self.span::<1, false, PLAIN>(y, x0, x1, s),
            (true, 1, true) => self.span::<1, true, PLAIN>(y, x0, x1, s),
            (true, _, false) => self.span::<2, false, PLAIN>(y, x0, x1, s),
            (true, _, true) => self.span::<2, true, PLAIN>(y, x0, x1, s),
        }
    }

    /// Draw a triangle. Returns how many pixels it covers, about.
    pub fn triangle(&mut self, p: [Vertex; 3]) -> u32 {
        // Its steps start from the leftmost corner.
        let first = if p[1].x <= p[0].x {
            if p[2].x <= p[1].x { p[2] } else { p[1] }
        } else if p[2].x < p[0].x {
            p[2]
        } else {
            p[0]
        };
        let mut v = p;
        v.sort_by_key(|v| v.y);
        let [a, b, c] = v;
        let cross = |p: fn(&Vertex) -> i64, q: fn(&Vertex) -> i64| {
            (p(&b) - p(&a)) * (q(&c) - q(&b)) - (p(&c) - p(&b)) * (q(&b) - q(&a))
        };
        let area = area(&v);
        if area == 0 {
            return 0;
        }
        macro_rules! slope {
            ($($f:tt)*) => {{
                let dx = ((cross(|v| v.$($f)* as i64, |v| v.y as i64) << 12) / area) as i32 as u32;
                let dy = ((cross(|v| v.x as i64, |v| v.$($f)* as i64) << 12) / area) as i32 as u32;
                let (dx, dy) = (dx << 12, dy << 12);
                let start = ((first.$($f)* as u32) << 12 | 1 << 11) << 12;
                let mut s = Slope { at: start, dx, dy };
                s.at = s.at(-first.x, -first.y);
                s
            }};
        }
        let slopes = [slope!(c[0]), slope!(c[1]), slope!(c[2]), slope!(u), slope!(v)];

        // The edges, in 1/2^32 pixels.
        let edge = |x: i32| ((x as i64) << 32) + (1 << 32) - (1 << 11);
        let step = |dx: i32, dy: i32| {
            if dy == 0 {
                return 0;
            }
            let (dx, dy) = ((dx as i64) << 32, dy as i64);
            (dx + dx.signum() * (dy - 1)) / dy
        };
        let long = step(c.x - a.x, c.y - a.y);
        let upper = step(b.x - a.x, b.y - a.y);
        let lower = step(c.x - b.x, c.y - b.y);
        let long_is_left = if a.y == b.y { b.x > a.x } else { upper > long };
        for (y0, y1, from, slope) in [(a.y, b.y, a, upper), (b.y, c.y, b, lower)] {
            for y in y0.max(self.min.1)..y1.min(self.max.1 + 1) {
                let l = (edge(a.x) + long * (y - a.y) as i64) >> 32;
                let s = (edge(from.x) + slope * (y - from.y) as i64) >> 32;
                let (x0, x1) = if long_is_left { (l, s) } else { (s, l) };
                self.any_span(y, x0 as i32, x1 as i32, &slopes);
            }
        }
        (area.unsigned_abs() / 2) as u32
    }

    /// A rectangle: no steps, no dither. `flip` runs the texture backwards.
    pub fn rectangle(&mut self, at: Vertex, w: i32, h: i32, flip: (bool, bool)) {
        let whole = |v: i32| (v as u32) << 24;
        let along = |v: i32, from: i32, flip: bool| {
            let step = if flip { whole(1).wrapping_neg() } else { whole(1) };
            whole(v).wrapping_sub(step.wrapping_mul(from as u32))
        };
        let flat = |v: i32| Slope { at: whole(v), dx: 0, dy: 0 };
        let u = if flip.0 { at.u | 1 } else { at.u };
        let sign = |flip: bool| if flip { whole(1).wrapping_neg() } else { whole(1) };
        let slopes = [
            flat(at.c[0]),
            flat(at.c[1]),
            flat(at.c[2]),
            Slope { at: along(u, at.x, flip.0), dx: sign(flip.0), dy: 0 },
            Slope { at: along(at.v, at.y, flip.1), dx: 0, dy: sign(flip.1) },
        ];
        self.dither = false;
        for y in at.y.max(self.min.1)..(at.y + h).min(self.max.1 + 1) {
            self.any_span(y, at.x, at.x + w, &slopes);
        }
    }

    pub fn line(&mut self, mut a: Vertex, mut b: Vertex) {
        let steps = (b.x - a.x).abs().max((b.y - a.y).abs());
        if (b.x - a.x).abs() >= 1024 || (b.y - a.y).abs() >= 512 {
            return;
        }
        if a.x >= b.x && steps > 0 {
            std::mem::swap(&mut a, &mut b);
        }
        let divide = |d: i32| {
            if steps == 0 {
                return 0;
            }
            let (d, n) = ((d as i64) << 32, steps as i64);
            (d + d.signum() * (n - 1)) / n
        };
        let (dx, dy) = (divide(b.x - a.x), divide(b.y - a.y));
        let half = 1i64 << 31;
        let mut x = ((a.x as i64) << 32) | (half - 1024);
        let mut y = (a.y as i64) << 32 | half;
        if dy < 0 {
            y -= 1024;
        }
        let dc: [i32; 3] = std::array::from_fn(|i| if steps == 0 { 0 } else { ((b.c[i] - a.c[i]) << 12) / steps });
        let mut c = a.c.map(|c| c << 12 | 1 << 11);
        for _ in 0..=steps {
            // Positions have eleven bits.
            let px = ((x >> 32) as i32) << 21 >> 21;
            let py = ((y >> 32) as i32) << 21 >> 21;
            if (self.min.0..=self.max.0).contains(&px)
                && (self.min.1..=self.max.1).contains(&py)
                && self.skip != Some(py & 1)
            {
                let d = if self.dither { DITHER[py as usize & 3][px as usize & 3] } else { 0 };
                let part = |i: usize| (((c[i] >> 12) + d).clamp(0, 255) >> 3) as u16;
                self.plot::<false, false>(py as usize * VRAM_W + px as usize, part(0) | part(1) << 5 | part(2) << 10);
            }
            x += dx;
            y += dy;
            for (c, d) in c.iter_mut().zip(dc) {
                *c += d;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The four ways to mix, against the plain arithmetic, on every pair of
    /// channel values, with the neighbouring channels at both extremes.
    #[test]
    fn mixing_keeps_channels_apart() {
        for b in 0..32u16 {
            for f in 0..32u16 {
                for others in [0, 0x7c1f] {
                    let (back, front) = (b << 5 | others, f << 5 | others);
                    let expect = [(b + f) / 2, (b + f).min(31), b.saturating_sub(f), (b + f / 4).min(31)];
                    for (mode, expect) in expect.into_iter().enumerate() {
                        assert_eq!(mix(back, front, mode as u32) >> 5 & 31, expect, "mode {mode}: {b} {f}");
                    }
                }
            }
        }
    }
}
