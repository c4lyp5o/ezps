//! The GPU: its two ports, the command queue, transfers to and from video
//! memory, and the picture it sends to the television.

use crate::accel::{self, Ink, Rect, Renderer, View};
use crate::raster::{self, Pen, Texture, VRAM_H, VRAM_W, Vertex, Vram};
use crate::state::Sync;

/// GP0 is in the middle of this.
#[derive(Clone, Copy, PartialEq, Default)]
enum Phase {
    #[default]
    Command,
    /// More points of a line, until the end mark.
    Line,
    /// Pixels from the processor.
    Upload,
}

/// A block of video memory being copied to or from the processor.
#[derive(Clone, Copy, Default)]
struct Block {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    at: u32,
}

impl Block {
    fn new(place: u32, size: u32) -> Self {
        Self {
            x: place & 0x3ff,
            y: place >> 16 & 0x1ff,
            w: (size.wrapping_sub(1) & 0x3ff) + 1,
            h: ((size >> 16).wrapping_sub(1) & 0x1ff) + 1,
            at: 0,
        }
    }

    /// Where the next pixel is in video memory, `None` after the last.
    fn next(&mut self) -> Option<usize> {
        if self.at >= self.w * self.h {
            return None;
        }
        let (x, y) = (self.x + self.at % self.w, self.y + self.at / self.w);
        self.at += 1;
        Some((y as usize & (VRAM_H - 1)) * VRAM_W + (x as usize & (VRAM_W - 1)))
    }

    fn done(&self) -> bool {
        self.at >= self.w * self.h
    }

    fn rect(&self) -> Rect {
        Rect { x: self.x as usize, y: self.y as usize, w: self.w as usize, h: self.h as usize }
    }

    fn sync(&mut self, s: &mut Sync) {
        crate::fields!(s, self.x, self.y, self.w, self.h, self.at);
    }
}

/// The picture as the television shows it.
#[derive(Clone, Default)]
pub struct Frame {
    pub w: usize,
    pub h: usize,
    /// 0x00RRGGBB, row by row.
    pub pixels: Vec<u32>,
}

pub struct Gpu {
    pub vram: Box<Vram>,
    words: Vec<u32>,
    phase: Phase,
    upload: Block,
    download: Block,
    downloading: bool,
    /// What GPUREAD answers when no block is being read.
    latch: u32,

    /// GP0(E1h), the texture page and drawing mode, bits 0-13.
    mode: u32,
    window: u32,
    area_min: u32,
    area_max: u32,
    offset: u32,
    mask: u32,
    texture: Texture,
    /// The palette in [`Texture::clut`]: its position and depth.
    clut_key: u32,

    /// GP1(08h), the display mode.
    display_mode: u32,
    display_start: u32,
    range_x: u32,
    range_y: u32,
    display_off: bool,
    /// GP1(09h): bit 11 of the mode may turn textures off.
    allow_plain: bool,
    pub dma_direction: u32,
    pub irq: bool,
    /// The field that is on the screen: 1 for the odd lines.
    pub field: u32,
    /// The line being shown is odd (or it is the second field's turn).
    pub odd: bool,
    pub in_vblank: bool,
    /// Work not yet paid for, in processor cycles.
    pub work: u32,
    pub frame: Frame,
    /// With 480 lines, both fields as they were shown last. Not in a state.
    fields: Frame,
    /// The graphics chip, when it does the drawing. `vram` is then behind in
    /// what was drawn, until [`Gpu::settle`]. Not in a state.
    hard: Option<Box<dyn Renderer>>,
    /// The graphics chip has a picture that is not in `frame` yet.
    waiting: bool,
}

impl Default for Gpu {
    fn default() -> Self {
        Self::new()
    }
}

/// Where in the memory the picture starts.
fn sx_sy(display_start: u32) -> (usize, usize) {
    (display_start as usize & 0x3ff, display_start as usize >> 10 & 0x1ff)
}

/// Where in the memory a palette is.
fn clut_at(clut: u32) -> (usize, usize) {
    ((clut as usize & 0x3f) * 16, clut as usize >> 6 & 0x1ff)
}

/// With 480 lines the television shows every other row, from row `first` on.
/// The game may be drawing the rows between them, for the next field. So they
/// come from the field before, or where something moved, from their neighbours.
/// `fields` holds both fields, as they were shown.
fn weave(frame: &mut Frame, fields: &mut Frame, first: usize) {
    if (fields.w, fields.h) != (frame.w, frame.h) {
        fields.clone_from(frame);
        return;
    }
    let (w, h) = (frame.w, frame.h);
    // Mark the dots that are not as their field had them before.
    for y in (first..h).step_by(2) {
        for (o, &n) in fields.pixels[y * w..][..w].iter_mut().zip(&frame.pixels[y * w..][..w]) {
            *o = if *o & 0xff_ffff == n { n } else { n | MOVED };
        }
    }
    let mut marks = vec![0; w + 2];
    for y in (1 - first..h).step_by(2) {
        let above = &fields.pixels[if y > 0 { y - 1 } else { 1 } * w..][..w];
        let below = &fields.pixels[if y + 1 < h { y + 1 } else { y - 1 } * w..][..w];
        let own = &fields.pixels[y * w..][..w];
        for (m, ((o, a), b)) in marks[1..].iter_mut().zip(own.iter().zip(above).zip(below)) {
            *m = o | a | b;
        }
        for (x, out) in frame.pixels[y * w..][..w].iter_mut().enumerate() {
            let (o, a, b) = (own[x], above[x], below[x]);
            let between = (a & b) + ((a ^ b) >> 1 & 0x7f_7f7f);
            let near = marks[x] | marks[x + 1] | marks[x + 2];
            *out = if near & MOVED != 0 { between & 0xff_ffff } else { o };
        }
    }
}

/// In [`Gpu::fields`]: the dot changed when it was shown last.
const MOVED: u32 = 1 << 24;

const NO_CLUT: u32 = u32::MAX;

impl Gpu {
    pub fn new() -> Self {
        let mut gpu = Self {
            vram: vec![0u16; VRAM_W * VRAM_H].into_boxed_slice().try_into().unwrap(),
            words: Vec::with_capacity(16),
            phase: Phase::Command,
            upload: Block::default(),
            download: Block::default(),
            downloading: false,
            latch: 0,
            mode: 0,
            window: 0,
            area_min: 0,
            area_max: 0,
            offset: 0,
            mask: 0,
            texture: Texture { depth: 0, base_x: 0, base_y: 0, and: (255, 255), or: (0, 0), clut: [0; 256] },
            clut_key: NO_CLUT,
            display_mode: 0,
            display_start: 0,
            range_x: 0,
            range_y: 0,
            display_off: true,
            allow_plain: false,
            dma_direction: 0,
            irq: false,
            field: 0,
            odd: false,
            in_vblank: false,
            work: 0,
            frame: Frame { w: 320, h: 240, pixels: vec![0; 320 * 240] },
            fields: Frame::default(),
            hard: None,
            waiting: false,
        };
        gpu.reset();
        gpu
    }

    fn reset(&mut self) {
        self.clear_queue();
        self.irq = false;
        self.display_off = true;
        self.dma_direction = 0;
        self.display_start = 0;
        self.range_x = 0x200 | (0x200 + 256 * 10) << 12;
        self.range_y = 0x10 | (0x10 + 240) << 10;
        self.display_mode = 0;
        self.set_mode(0);
        self.set_window(0);
        (self.area_min, self.area_max, self.offset, self.mask) = (0, 0, 0, 0);
    }

    fn clear_queue(&mut self) {
        self.words.clear();
        if self.phase == Phase::Upload {
            self.uploaded();
        }
        self.phase = Phase::Command;
        self.downloading = false;
        self.clut_key = NO_CLUT;
    }

    /// Draw on the graphics chip, `scale` times finer, or with 0 as the
    /// console does. When the chip does not start, that is also what is left.
    pub fn accelerate(&mut self, scale: u32) -> Result<(), String> {
        self.set_hard(None);
        if scale > 0 {
            self.set_hard(Some(accel::open(scale)?));
        }
        Ok(())
    }

    pub(crate) fn set_hard(&mut self, hard: Option<Box<dyn Renderer>>) {
        self.settle();
        self.hard = hard;
        self.waiting = false;
        self.renew();
    }

    pub(crate) fn take_hard(&mut self) -> Option<Box<dyn Renderer>> {
        self.hard.take()
    }

    /// `vram` is new all over.
    fn renew(&mut self) {
        self.fields = Frame::default();
        if let Some(hard) = &mut self.hard {
            hard.upload(&self.vram, Rect::ALL);
        }
    }

    /// Bring `vram` up to date with what the graphics chip has drawn.
    pub fn settle(&mut self) {
        if let Some(hard) = &mut self.hard {
            hard.settle(&mut self.vram, Rect::ALL);
            // The palette was read from what may have been behind.
            if self.clut_key != NO_CLUT {
                self.read_clut(self.clut_key & 0x7fff, self.clut_key >> 16);
            }
        }
    }

    /// Bring `frame` up to date with the graphics chip.
    pub fn fetch(&mut self) {
        if std::mem::take(&mut self.waiting)
            && let Some(hard) = &mut self.hard
        {
            hard.picture(&mut self.frame);
        }
    }

    /// The processor's pixels are all there, or no more will come.
    fn uploaded(&mut self) {
        self.phase = Phase::Command;
        if let Some(hard) = &mut self.hard {
            hard.upload(&self.vram, self.upload.rect());
        }
    }

    pub fn pal(&self) -> bool {
        self.display_mode & 8 != 0
    }

    fn interlaced(&self) -> bool {
        self.display_mode & 0x20 != 0
    }

    /// 480 lines, half of them each field.
    fn tall(&self) -> bool {
        self.display_mode & 0x24 == 0x24
    }

    /// How many video clocks a pixel takes.
    pub fn dot(&self) -> u32 {
        if self.display_mode & 0x40 != 0 { 7 } else { [10, 8, 5, 4][self.display_mode as usize & 3] }
    }

    /// First line without picture, and how many there are in all.
    pub fn lines(&self) -> (u32, u32) {
        let last = self.range_y >> 10 & 0x3ff;
        if self.pal() { (last.clamp(200, 310), 314) } else { (last.clamp(200, 260), 263) }
    }

    pub fn status(&self) -> u32 {
        let m = self.display_mode;
        let ready = self.phase == Phase::Command && self.words.is_empty() && !self.downloading;
        let request = match self.dma_direction {
            0 => 0,
            1 => 1,
            2 => (!self.downloading) as u32,
            _ => self.downloading as u32,
        };
        self.mode & 0x7ff
            | (self.mask & 3) << 11
            | ((!self.interlaced() || self.field == 0) as u32) << 13
            | (m >> 7 & 1) << 14
            | (self.mode >> 11 & 1) << 15
            | (m >> 6 & 1) << 16
            | (m & 3) << 17
            | (m >> 2 & 1) << 19
            | (m >> 3 & 1) << 20
            | (m >> 4 & 1) << 21
            | (m >> 5 & 1) << 22
            | (self.display_off as u32) << 23
            | (self.irq as u32) << 24
            | request << 25
            | (ready as u32) << 26
            | (self.downloading as u32) << 27
            // Programs wait for this one even while a block is to be read.
            | 1 << 28
            | self.dma_direction << 29
            | ((self.odd && !self.in_vblank) as u32) << 31
    }

    pub fn read(&mut self) -> u32 {
        if self.downloading {
            let mut v = 0;
            for i in 0..2 {
                if let Some(at) = self.download.next() {
                    v |= (self.vram[at] as u32) << (i * 16);
                }
            }
            self.latch = v;
            self.downloading = !self.download.done();
        }
        self.latch
    }

    /// GP1, the display port.
    pub fn control(&mut self, v: u32) {
        match v >> 24 & 0x3f {
            0x00 => self.reset(),
            0x01 => self.clear_queue(),
            0x02 => self.irq = false,
            0x03 => self.display_off = v & 1 != 0,
            0x04 => self.dma_direction = v & 3,
            0x05 => self.display_start = v & 0x7_ffff,
            0x06 => self.range_x = v & 0xff_ffff,
            0x07 => self.range_y = v & 0xf_ffff,
            0x08 => self.display_mode = v & 0xff,
            0x09 => self.allow_plain = v & 1 != 0,
            0x10..=0x1f => match v & 0xf {
                2 => self.latch = self.window,
                3 => self.latch = self.area_min,
                4 => self.latch = self.area_max,
                5 => self.latch = self.offset,
                7 => self.latch = 2,
                8 => self.latch = 0,
                _ => {}
            },
            _ => {}
        }
    }

    // ---- GP0 ---------------------------------------------------------------

    /// How many words the command that starts with `word` has.
    fn length(word: u32) -> usize {
        let op = word >> 24;
        match op >> 5 {
            0 if op == 2 => 3,
            1 => {
                let corners = if op & 8 != 0 { 4 } else { 3 };
                let (shaded, textured) = (op & 0x10 != 0, op & 4 != 0);
                corners * (1 + shaded as usize + textured as usize) + !shaded as usize
            }
            2 => 3 + (op & 0x10 != 0) as usize,
            3 => 2 + (op & 4 != 0) as usize + (op & 0x18 == 0) as usize,
            4 => 4,
            5 | 6 => 3,
            _ => 1,
        }
    }

    /// GP0, the drawing port.
    pub fn write(&mut self, word: u32) {
        match self.phase {
            Phase::Upload => {
                let (set, check) = (((self.mask & 1) as u16) << 15, self.mask & 2 != 0);
                for i in 0..2 {
                    if let Some(at) = self.upload.next()
                        && !(check && self.vram[at] & 0x8000 != 0)
                    {
                        self.vram[at] = (word >> (i * 16)) as u16 | set;
                    }
                }
                if self.upload.done() {
                    self.uploaded();
                }
            }
            Phase::Line => {
                let shaded = self.words[0] >> 28 & 1 != 0;
                // The mark can only come where a new point starts.
                if self.words.len() == 2 && word & 0xf000_f000 == 0x5000_5000 {
                    self.words.clear();
                    self.phase = Phase::Command;
                    return;
                }
                self.words.push(word);
                self.continue_line(shaded);
            }
            Phase::Command => {
                self.words.push(word);
                if self.words.len() == Self::length(self.words[0]) {
                    self.run();
                }
            }
        }
    }

    /// With a whole point in, draw from the last one to it.
    fn continue_line(&mut self, shaded: bool) {
        // The words are: command and colour, last point, (colour,) new point.
        let full = if shaded { 4 } else { 3 };
        if self.words.len() < full {
            return;
        }
        let op = self.words[0];
        let from = self.words[1];
        let (colour, to) = if shaded { (self.words[2], self.words[3]) } else { (op, self.words[2]) };
        self.draw_line(op, op, from, colour, to);
        self.words.clear();
        self.words.push(op & 0xff00_0000 | colour & 0xff_ffff);
        self.words.push(to);
    }

    fn run(&mut self) {
        let w = std::mem::take(&mut self.words);
        let op = w[0] >> 24;
        match op >> 5 {
            0 => match op {
                0x01 => self.clut_key = NO_CLUT,
                0x02 => self.fill(w[0], w[1], w[2]),
                0x1f => self.irq = true,
                _ => {}
            },
            1 => self.polygon(&w),
            2 => {
                let shaded = op & 0x10 != 0;
                let (colour, to) = if shaded { (w[2], w[3]) } else { (w[0], w[2]) };
                self.draw_line(w[0], w[0], w[1], colour, to);
                if op & 8 != 0 {
                    self.phase = Phase::Line;
                    self.words = w;
                    self.words.clear();
                    self.words.push(op << 24 | colour & 0xff_ffff);
                    self.words.push(to);
                    return;
                }
            }
            3 => self.sprite(&w),
            4 => self.copy(w[1], w[2], w[3]),
            5 => {
                self.upload = Block::new(w[1], w[2]);
                self.phase = Phase::Upload;
                if let Some(hard) = &mut self.hard {
                    hard.settle(&mut self.vram, self.upload.rect());
                }
            }
            6 => {
                self.download = Block::new(w[1], w[2]);
                if let Some(hard) = &mut self.hard {
                    hard.settle(&mut self.vram, self.download.rect());
                }
                self.downloading = true;
            }
            _ => match op {
                0xe1 => self.set_mode(w[0] & if self.allow_plain { 0x3fff } else { 0x37ff }),
                0xe2 => self.set_window(w[0] & 0xf_ffff),
                0xe3 => self.area_min = w[0] & 0xf_ffff,
                0xe4 => self.area_max = w[0] & 0xf_ffff,
                0xe5 => self.offset = w[0] & 0x3f_ffff,
                0xe6 => self.mask = w[0] & 3,
                _ => {}
            },
        }
        // Keep the queue's memory for the next command.
        self.words = w;
        self.words.clear();
    }

    fn set_mode(&mut self, mode: u32) {
        self.mode = mode;
        self.texture.base_x = (mode as usize & 15) * 64;
        self.texture.base_y = (mode as usize >> 4 & 1) * 256;
        self.texture.depth = (mode >> 7 & 3).min(2);
    }

    fn set_window(&mut self, v: u32) {
        self.window = v;
        let part = |n: u32| (v >> n & 31) as u8;
        self.texture.and = (!(part(0) << 3), !(part(5) << 3));
        self.texture.or = ((part(10) & part(0)) << 3, (part(15) & part(5)) << 3);
    }

    /// Bring the palette at `clut` into the GPU's cache, if another is there.
    fn load_clut(&mut self, clut: u32) {
        let depth = self.texture.depth;
        let key = clut & 0x7fff | depth << 16;
        // All 256 colours have the first 16 with them.
        if depth == 2 || key == self.clut_key || key | 1 << 16 == self.clut_key {
            return;
        }
        self.clut_key = key;
        self.work += self.read_clut(clut, depth) / 2;
    }

    /// Read a palette, and return its length.
    fn read_clut(&mut self, clut: u32, depth: u32) -> u32 {
        let (x, y) = clut_at(clut);
        let count = if depth == 0 { 16 } else { 256 };
        for i in 0..count {
            self.texture.clut[i] = self.vram[y * VRAM_W + ((x + i) & (VRAM_W - 1))];
        }
        count as u32
    }

    /// [`Self::pen`] for the graphics chip.
    fn ink(&self, op: u32, textured: bool, clut: u32) -> Ink {
        let t = &self.texture;
        let corner = |v: u32| ((v & 0x3ff) as i32, (v >> 10 & 0x1ff) as i32);
        Ink {
            depth: if textured { t.depth } else { 3 },
            page: (t.base_x, t.base_y),
            clut: clut_at(clut),
            and: t.and,
            or: t.or,
            raw: textured && op & 1 != 0,
            semi: op & 2 != 0,
            blend: self.mode >> 5 & 3,
            set_mask: self.mask & 1 != 0,
            check_mask: self.mask & 2 != 0,
            min: corner(self.area_min),
            max: corner(self.area_max),
        }
    }

    fn pen(&mut self, op: u32, textured: bool) -> Pen<'_> {
        let skip = self.tall() && self.mode & 0x400 == 0;
        let corner = |v: u32| ((v & 0x3ff) as i32, (v >> 10 & 0x1ff) as i32);
        Pen {
            vram: &mut self.vram,
            texture: &self.texture,
            min: corner(self.area_min),
            max: corner(self.area_max),
            textured,
            raw: textured && op & 1 != 0,
            semi: op & 2 != 0,
            blend: self.mode >> 5 & 3,
            dither: self.mode & 0x200 != 0,
            set_mask: self.mask & 1 != 0,
            check_mask: self.mask & 2 != 0,
            skip: skip.then_some(self.field as i32),
        }
    }

    /// A point of a command, moved by the drawing offset.
    fn point(&self, word: u32) -> (i32, i32) {
        let part = |v: u32| (v << 21) as i32 >> 21;
        let x = part(word) + part(self.offset);
        let y = part(word >> 16) + part(self.offset >> 11);
        (x, y)
    }

    fn colour(word: u32) -> [i32; 3] {
        [word & 0xff, word >> 8 & 0xff, word >> 16 & 0xff].map(|v| v as i32)
    }

    fn polygon(&mut self, w: &[u32]) {
        let op = w[0] >> 24;
        let (shaded, textured) = (op & 0x10 != 0, op & 4 != 0);
        let corners = if op & 8 != 0 { 4 } else { 3 };
        let mut v = [Vertex::default(); 4];
        let mut words = w.iter().copied();
        let mut colour = words.next().unwrap();
        for (i, v) in v.iter_mut().take(corners).enumerate() {
            if shaded && i > 0 {
                colour = words.next().unwrap();
            }
            (v.x, v.y) = self.point(words.next().unwrap());
            v.c = Self::colour(colour);
            if textured {
                let t = words.next().unwrap();
                (v.u, v.v) = ((t & 0xff) as i32, (t >> 8 & 0xff) as i32);
                if i == 1 {
                    let plain = (self.allow_plain as u32) << 11;
                    self.set_mode(self.mode & !0x9ff | t >> 16 & (0x1ff | plain));
                }
            }
        }
        if textured {
            self.load_clut(w[2] >> 16);
        }
        let both = [[v[0], v[1], v[2]], [v[1], v[2], v[3]]];
        let ink = self.ink(op, textured, w.get(2).map_or(0, |w| w >> 16));
        let mut pixels = 0;
        if let Some(hard) = &mut self.hard {
            for v in &both[..corners - 2] {
                let area = raster::area(v);
                if area != 0 {
                    hard.triangle(&ink, v);
                    pixels += (area.unsigned_abs() / 2) as u32;
                }
            }
        } else {
            let mut pen = self.pen(op, textured);
            // Dither goes with light that changes: shading, or colour on a texture.
            pen.dither &= shaded || textured && op & 1 == 0;
            for v in &both[..corners - 2] {
                pixels += pen.triangle(*v);
            }
        }
        let each = 1 + textured as u32 + (op & 2 != 0) as u32;
        self.work += 40 * (corners as u32 - 2) + (pixels * each) * 5 / 16;
    }

    fn sprite(&mut self, w: &[u32]) {
        let op = w[0] >> 24;
        let textured = op & 4 != 0;
        let (x, y) = self.point(w[1]);
        let mut at = Vertex { x, y, c: Self::colour(w[0]), u: 0, v: 0 };
        if textured {
            (at.u, at.v) = ((w[2] & 0xff) as i32, (w[2] >> 8 & 0xff) as i32);
            self.load_clut(w[2] >> 16);
        }
        let (width, height) = match op >> 3 & 3 {
            0 => {
                let size = w[2 + textured as usize];
                ((size & 0x3ff) as i32, (size >> 16 & 0x1ff) as i32)
            }
            1 => (1, 1),
            2 => (8, 8),
            _ => (16, 16),
        };
        let flip = (self.mode & 0x1000 != 0, self.mode & 0x2000 != 0);
        let ink = self.ink(op, textured, w.get(2).map_or(0, |w| w >> 16));
        match &mut self.hard {
            Some(hard) => hard.rectangle(&ink, at, width, height, flip),
            None => self.pen(op, textured).rectangle(at, width, height, flip),
        }
        let each = 1 + textured as u32 + (op & 2 != 0) as u32;
        self.work += 16 + (width * height) as u32 * each * 5 / 16;
    }

    fn draw_line(&mut self, op: u32, c0: u32, p0: u32, c1: u32, p1: u32) {
        let corner = |(x, y), c| Vertex { x, y, c: Self::colour(c), u: 0, v: 0 };
        let (a, b) = (corner(self.point(p0), c0), corner(self.point(p1), c1));
        let ink = self.ink(op >> 24, false, 0);
        match &mut self.hard {
            Some(hard) => hard.line(&ink, a, b),
            None => self.pen(op >> 24, false).line(a, b),
        }
        self.work += 16 + (b.x - a.x).unsigned_abs().max((b.y - a.y).unsigned_abs()).min(1024);
    }

    /// Fill a block, whatever the mask and the drawing area say.
    fn fill(&mut self, colour: u32, place: u32, size: u32) {
        let (x, y) = (place as usize & 0x3f0, place as usize >> 16 & 0x1ff);
        let (w, h) = (((size as usize & 0x3ff) + 15) & !15, size as usize >> 16 & 0x1ff);
        self.work += 30 + (h * (w / 8 + 9)) as u32 * 7 / 11;
        if let Some(hard) = &mut self.hard {
            return hard.fill(Self::colour(colour).map(|v| v >> 3), Rect { x, y, w, h });
        }
        let c = Self::colour(colour).map(|v| v as u16 >> 3);
        let c = c[0] | c[1] << 5 | c[2] << 10;
        let skip = self.tall() && self.mode & 0x400 == 0;
        for row in 0..h {
            let row = (y + row) & (VRAM_H - 1);
            if skip && row as u32 & 1 == self.field {
                continue;
            }
            let line = &mut self.vram[row * VRAM_W..][..VRAM_W];
            for i in 0..w {
                line[(x + i) & (VRAM_W - 1)] = c;
            }
        }
    }

    fn copy(&mut self, from: u32, to: u32, size: u32) {
        let (from, to) = (Block::new(from, size), Block::new(to, size));
        let (set, check) = (((self.mask & 1) as u16) << 15, self.mask & 2 != 0);
        self.work += from.w * from.h * 2 * 7 / 11;
        if let Some(hard) = &mut self.hard {
            if !check && hard.copy(from.rect(), to.rect(), set != 0) {
                return;
            }
            hard.settle(&mut self.vram, from.rect());
            hard.settle(&mut self.vram, to.rect());
        }
        let mut line = [0; VRAM_W];
        for row in 0..from.h as usize {
            let src = ((from.y as usize + row) & (VRAM_H - 1)) * VRAM_W;
            let dst = ((to.y as usize + row) & (VRAM_H - 1)) * VRAM_W;
            // It goes through a buffer of 128 pixels, a stretch at a time.
            for start in (0..from.w as usize).step_by(128) {
                let count = (from.w as usize - start).min(128);
                for (i, p) in line[..count].iter_mut().enumerate() {
                    *p = self.vram[src + ((from.x as usize + start + i) & (VRAM_W - 1))];
                }
                for (i, p) in line[..count].iter().enumerate() {
                    let at = dst + ((to.x as usize + start + i) & (VRAM_W - 1));
                    if !(check && self.vram[at] & 0x8000 != 0) {
                        self.vram[at] = p | set;
                    }
                }
            }
        }
        if let Some(hard) = &mut self.hard {
            hard.upload(&self.vram, to.rect());
        }
    }

    // ---- the picture -------------------------------------------------------

    /// Make the picture that has just been shown.
    pub fn show(&mut self) {
        let dot = self.dot() as i32;
        let w = if self.display_mode & 0x40 != 0 { 368 } else { [256, 320, 512, 640][self.display_mode as usize & 3] };
        let scale = if self.tall() { 2 } else { 1 };
        // The part of the screen that a television shows.
        let (top, lines) = if self.pal() { (35, 256) } else { (16, 240) };
        let h = lines * scale as usize;
        let (x1, x2) = ((self.range_x & 0xfff) as i32, (self.range_x >> 12) as i32);
        let (y1, y2) = ((self.range_y & 0x3ff) as i32, (self.range_y >> 10) as i32);
        let shown = (((x2 - x1) / dot + 2) & !3).clamp(0, 1024);
        // Pictures start near 260h. Small differences only centre them.
        let left = (x1 - 0x260) / dot;
        let left = if left.abs() * dot < 80 || shown > w { (w - shown) / 2 } else { left };

        let (sx, sy) = sx_sy(self.display_start);
        let deep = self.display_mode & 0x10 != 0;
        self.waiting = false;
        if let Some(hard) = &mut self.hard
            && !self.display_off
        {
            let rows = (y2 - y1).max(0) * scale;
            if !deep {
                let at = (left, (y1 - top) * scale, shown, rows);
                hard.show(&View { w: w as usize, h, from: (sx, sy), at, tall: scale == 2 });
                self.waiting = true;
                return;
            }
            // Movies have colours of another kind. They are drawn below.
            let part = Rect { x: sx, y: sy, w: (shown as usize * 3).div_ceil(2), h: rows as usize };
            hard.settle(&mut self.vram, part);
        }
        let first = (sy as i32 + (top - y1) * scale + self.field as i32) & 1;
        let f = &mut self.frame;
        (f.w, f.h) = (w as usize, h);
        f.pixels.clear();
        f.pixels.resize(f.w * h, 0);
        if self.display_off {
            self.fields = Frame::default();
            return;
        }
        for row in 0..((y2 - y1).max(0) * scale) as usize {
            let y = (y1 - top) * scale + row as i32;
            if !(0..h as i32).contains(&y) {
                continue;
            }
            let line = &self.vram[((sy + row) & (VRAM_H - 1)) * VRAM_W..][..VRAM_W];
            let out = &mut f.pixels[y as usize * w as usize..][..w as usize];
            let from = (-left).max(0);
            for i in from..shown.min(w - left) {
                let i = i as usize;
                out[(left + i as i32) as usize] = if deep {
                    let byte = |n: usize| {
                        let n = i * 3 + n;
                        (line[(sx + n / 2) & (VRAM_W - 1)] >> (n % 2 * 8) & 0xff) as u32
                    };
                    byte(0) << 16 | byte(1) << 8 | byte(2)
                } else {
                    let p = line[(sx + i) & (VRAM_W - 1)] as u32;
                    let wide = |v: u32| (v & 31) << 3 | (v & 31) >> 2;
                    wide(p) << 16 | wide(p >> 5) << 8 | wide(p >> 10)
                };
            }
        }
        if self.tall() {
            weave(&mut self.frame, &mut self.fields, first as usize);
        } else {
            self.fields = Frame::default();
        }
    }

    /// A new field starts.
    pub fn next_field(&mut self) {
        self.field = if self.interlaced() { self.field ^ 1 } else { 0 };
    }

    /// Line `n` starts.
    pub fn next_line(&mut self, n: u32) {
        self.odd = if self.interlaced() { self.field != 0 } else { n & 1 != 0 };
    }

    pub fn sync(&mut self, s: &mut Sync) {
        let mut phase = self.phase as u8;
        crate::fields!(
            s, self.words, phase, self.downloading, self.latch, self.mode, self.window, self.area_min, self.area_max,
            self.offset, self.mask, self.texture.clut, self.clut_key, self.display_mode, self.display_start,
            self.range_x, self.range_y, self.display_off, self.allow_plain, self.dma_direction, self.irq, self.field, self.odd,
            self.in_vblank, self.work,
        );
        self.upload.sync(s);
        self.download.sync(s);
        self.phase = match phase {
            1 => Phase::Line,
            2 => Phase::Upload,
            _ => Phase::Command,
        };
        if s.reading() {
            if self.words.len() > 16 || self.phase == Phase::Line && self.words.len() < 2 {
                s.fail("the state's drawing queue is broken");
                self.clear_queue();
            }
            self.set_mode(self.mode);
            self.set_window(self.window);
            self.renew();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Show a field of a 640 by 480 picture. The game draws a white bar four
    /// rows high at `y`, in the rows that are not shown, as games do.
    fn field(gpu: &mut Gpu, y: usize) {
        gpu.show();
        gpu.next_field();
        for (n, row) in gpu.vram.as_chunks_mut::<VRAM_W>().0.iter_mut().enumerate() {
            if n & 1 != gpu.field as usize {
                row.fill(if (y..y + 4).contains(&n) { 0x7fff } else { 0 });
            }
        }
    }

    #[test]
    fn half_pictures_show_no_combs() {
        let mut gpu = Gpu::new();
        gpu.control(0x0300_0000);
        gpu.control(0x0800_0027);
        let bar = |gpu: &Gpu| -> Vec<usize> {
            (0..480).filter(|y| gpu.frame.pixels[y * gpu.frame.w + 300] == 0xff_ffff).collect()
        };
        for _ in 0..6 {
            field(&mut gpu, 100);
        }
        assert_eq!(bar(&gpu), [100, 101, 102, 103], "still, it is as sharp as it was drawn");
        for y in (110..200).step_by(10) {
            field(&mut gpu, y);
            let rows = bar(&gpu);
            assert!(rows.windows(2).all(|r| r[1] == r[0] + 1), "one bar, not two: {rows:?}");
        }
        for _ in 0..6 {
            field(&mut gpu, 200);
        }
        assert_eq!(bar(&gpu), [200, 201, 202, 203]);
    }
}
