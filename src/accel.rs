//! Drawing on the computer's own graphics chip, in place of [`crate::raster`]:
//! what the GPU asks of it, and how to start it. The drawing itself is in
//! `hard.rs`, which needs the feature `gl`.

use crate::gpu::Frame;
use crate::raster::{VRAM_H, VRAM_W, Vertex, Vram};

/// How many times finer it can draw, each way. 0 is off.
pub const SCALES: [u32; 3] = [0, 2, 4];

/// The setting after `scale`, round and round.
pub fn next(scale: u32) -> u32 {
    let i = SCALES.iter().position(|&s| s == scale).unwrap_or(0);
    SCALES[(i + 1) % SCALES.len()]
}

pub fn label(scale: u32) -> String {
    match scale {
        0 => "Acceleration: off".into(),
        n => format!("Acceleration: {n}x"),
    }
}

/// Part of the video memory. It may go over the edges, and is then on the
/// other side.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

impl Rect {
    pub const ALL: Self = Self { x: 0, y: 0, w: VRAM_W, h: VRAM_H };

    /// The parts, none of which goes over an edge.
    pub fn parts(self) -> impl Iterator<Item = Rect> {
        let cut = |at: usize, len: usize, size: usize| {
            let (at, len) = (at % size, len.min(size));
            let first = len.min(size - at);
            [(at, first), (0, len - first)]
        };
        let rows = cut(self.y, self.h, VRAM_H);
        cut(self.x, self.w, VRAM_W)
            .into_iter()
            .flat_map(move |(x, w)| rows.map(|(y, h)| Rect { x, y, w, h }))
            .filter(|r| r.w > 0 && r.h > 0)
    }
}

/// How to draw one thing. The same as [`crate::raster::Pen`], without dither:
/// there are colours enough.
#[derive(Clone, Copy, Debug)]
pub struct Ink {
    /// 0: 4 bits, 1: 8 bits, 2: 15 bits, 3: no texture.
    pub depth: u32,
    pub page: (usize, usize),
    pub clut: (usize, usize),
    pub and: (u8, u8),
    pub or: (u8, u8),
    pub raw: bool,
    pub semi: bool,
    pub blend: u32,
    pub set_mask: bool,
    pub check_mask: bool,
    /// First and last pixel that may be drawn.
    pub min: (i32, i32),
    pub max: (i32, i32),
}

/// Which part of the memory is on the television, and where.
#[derive(Clone, Copy, Debug)]
pub struct View {
    /// The whole picture.
    pub w: usize,
    pub h: usize,
    /// Its first pixel in the memory.
    pub from: (usize, usize),
    /// Where the memory's part is in the picture: x, y, width, height. The
    /// rest is black.
    pub at: (i32, i32, i32, i32),
    /// 480 lines.
    pub tall: bool,
}

/// It has the video memory, drawn finer. What it has drawn comes back to the
/// processor's copy with [`Renderer::settle`].
pub trait Renderer {
    fn triangle(&mut self, ink: &Ink, v: &[Vertex; 3]);
    fn rectangle(&mut self, ink: &Ink, at: Vertex, w: i32, h: i32, flip: (bool, bool));
    fn line(&mut self, ink: &Ink, a: Vertex, b: Vertex);
    /// Fill with a colour of 5 bits a part.
    fn fill(&mut self, colour: [i32; 3], to: Rect);
    /// Copy within the memory. False, with nothing done, when the processor's
    /// copy is as good a place to do it.
    fn copy(&mut self, from: Rect, to: Rect, set_mask: bool) -> bool;
    /// Bring this part of `vram` up to date.
    fn settle(&mut self, vram: &mut Vram, part: Rect);
    /// This part of `vram` has new pixels.
    fn upload(&mut self, vram: &Vram, part: Rect);
    /// Keep this as the picture.
    fn show(&mut self, view: &View);
    /// The picture kept last.
    fn picture(&mut self, frame: &mut Frame);
}

/// Start the graphics chip, to draw `scale` times finer.
#[cfg(feature = "gl")]
pub fn open(scale: u32) -> Result<Box<dyn Renderer>, String> {
    Ok(Box::new(crate::hard::Hard::new(scale as usize)?))
}

#[cfg(not(feature = "gl"))]
pub fn open(_: u32) -> Result<Box<dyn Renderer>, String> {
    Err("this build of ezps has no graphics acceleration".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_go_round_the_edges() {
        let parts: Vec<Rect> = Rect { x: 1000, y: 500, w: 40, h: 20 }.parts().collect();
        let r = |x, y, w, h| Rect { x, y, w, h };
        assert_eq!(parts, [r(1000, 500, 24, 12), r(1000, 0, 24, 8), r(0, 500, 16, 12), r(0, 0, 16, 8)]);
        assert_eq!(Rect::ALL.parts().collect::<Vec<_>>(), [Rect::ALL]);
    }
}
