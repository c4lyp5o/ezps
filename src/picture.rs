//! From the console's picture, whose pixels are not square, to a screen: the
//! PlayStation shows 256 to 640 pixels in each line, always 4 to 3.

use std::path::Path;

use crate::video::{Filter, Scaler};

/// Fits pictures to a size, through a filter. Keeps its buffers.
#[derive(Default)]
pub struct Fit {
    scaler: Scaler,
    line: Vec<u32>,
    out: Vec<u32>,
}

/// Where pixel `i` of `n` comes from among `from`: the first pixel it touches
/// and how much of the next one, of 256. Every pixel keeps hard edges.
fn source(i: usize, n: usize, from: usize) -> (usize, u32) {
    let (start, end) = (i * from, (i + 1) * from);
    let first = start / n;
    let edge = (first + 1) * n;
    let next = if end > edge { ((end - edge) * 256 / from.max(1)).min(256) as u32 } else { 0 };
    (first, if first + 1 < from { next } else { 0 })
}

fn mix(a: u32, b: u32, part: u32) -> u32 {
    let one = |mask: u32| ((a & mask) * (256 - part) + (b & mask) * part) >> 8 & mask;
    one(0xff_00ff) | one(0x00_ff00)
}

impl Fit {
    /// The picture (`w` by `h`) as `to_w` by `to_h` pixels.
    pub fn run(&mut self, filter: Filter, src: &[u32], w: usize, h: usize, to_w: usize, to_h: usize) -> &[u32] {
        self.out.resize(to_w * to_h, 0);
        if w == 0 || h == 0 || src.len() != w * h {
            self.out.fill(0);
            return &self.out;
        }
        let (src, w, h) = if filter == Filter::Nearest {
            (src, w, h)
        } else {
            self.scaler.filter = filter;
            let factor = to_h.div_ceil(h).clamp(1, 8);
            (self.scaler.run(src, w, h, factor), w * factor, h * factor)
        };
        let columns: Vec<(usize, u32)> = (0..to_w).map(|x| source(x, to_w, w)).collect();
        // Two source lines, made as wide as the screen.
        self.line.resize(to_w * 2, 0);
        let (mut a, mut b) = self.line.split_at_mut(to_w);
        let (mut in_a, mut in_b) = (usize::MAX, usize::MAX);
        let widen = |y: usize, out: &mut [u32]| {
            let line = &src[y * w..][..w];
            for (o, &(x, part)) in out.iter_mut().zip(&columns) {
                *o = if part == 0 { line[x] } else { mix(line[x], line[x + 1], part) };
            }
        };
        for (y, out) in self.out.chunks_exact_mut(to_w).enumerate() {
            let (line, part) = source(y, to_h, h);
            if in_a != line {
                if in_b == line {
                    std::mem::swap(&mut a, &mut b);
                    std::mem::swap(&mut in_a, &mut in_b);
                } else {
                    widen(line, a);
                    in_a = line;
                }
            }
            if part == 0 {
                out.copy_from_slice(a);
                continue;
            }
            if in_b != line + 1 {
                widen(line + 1, b);
                in_b = line + 1;
            }
            for ((o, &a), &b) in out.iter_mut().zip(&*a).zip(&*b) {
                *o = mix(a, b, part);
            }
        }
        &self.out
    }
}

/// Write 0x00RRGGBB pixels as a PNG.
pub fn write_png(path: &Path, pixels: &[u32], width: usize) -> Result<(), String> {
    let rgb: Vec<u8> = pixels.iter().flat_map(|&p| [(p >> 16) as u8, (p >> 8) as u8, p as u8]).collect();
    let file = std::fs::File::create(path).map_err(|e| format!("cannot create {}: {e}", path.display()))?;
    let mut out = png::Encoder::new(std::io::BufWriter::new(file), width as u32, (pixels.len() / width) as u32);
    out.set_color(png::ColorType::Rgb);
    let mut out = out.write_header().map_err(|e| format!("cannot write PNG header: {e}"))?;
    out.write_image_data(&rgb).map_err(|e| format!("cannot write PNG pixels: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_steps_keep_every_pixel() {
        let src = [1, 2, 3, 4, 5, 6];
        let mut f = Fit::default();
        assert_eq!(f.run(Filter::Nearest, &src, 3, 2, 3, 2), src);
        assert_eq!(f.run(Filter::Nearest, &src, 3, 2, 6, 4)[..12], [1, 1, 2, 2, 3, 3, 1, 1, 2, 2, 3, 3]);
    }

    #[test]
    fn odd_steps_mix_only_at_edges() {
        // Two pixels over three: the middle one is half of each.
        let mut f = Fit::default();
        assert_eq!(f.run(Filter::Nearest, &[0, 0xffffff], 2, 1, 3, 1), [0, 0x7f7f7f, 0xffffff]);
        assert_eq!(f.run(Filter::Nearest, &[0, 0xffffff], 1, 2, 1, 3), [0, 0x7f7f7f, 0xffffff]);
    }

    #[test]
    fn every_picture_size_and_filter_fits() {
        let mut f = Fit::default();
        for (w, h) in [(256, 240), (320, 240), (368, 240), (512, 240), (640, 480), (320, 256), (640, 512)] {
            for filter in Filter::ALL {
                for (tw, th) in [(640, 480), (1280, 960), (321, 200)] {
                    let out = f.run(filter, &vec![0x808080; w * h], w, h, tw, th);
                    assert_eq!(out.len(), tw * th);
                    if filter == Filter::Nearest {
                        assert!(out.iter().all(|&p| p == 0x808080 || p == 0x7f7f7f));
                    }
                }
            }
        }
        assert!(f.run(Filter::Nearest, &[], 0, 0, 4, 4).iter().all(|&p| p == 0));
    }
}
