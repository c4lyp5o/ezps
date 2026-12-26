//! Where everything goes on the screen, and what a touch presses. Plain
//! geometry, so it is tested on the desktop.

use ezps::sio::button;

/// The canvas is the screen divided by a whole number, so text and
/// controls keep a sensible size and the system scales it up evenly.
const CANVAS_SHORT_SIDE: usize = 540;
/// Rows between the status bar and the picture.
const GAP: usize = 8;

/// The canvas size for a `screen_w` x `screen_h` window.
pub fn canvas_size(screen_w: usize, screen_h: usize) -> (usize, usize) {
    let short = screen_w.min(screen_h).max(1);
    let k = (short / CANVAS_SHORT_SIDE).max(1);
    ((screen_w / k).max(320), (screen_h / k).max(320))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Circle {
    pub x: f32,
    pub y: f32,
    pub r: f32,
}

impl Circle {
    /// Whether (x, y) is within `reach` radii of the centre.
    fn reaches(&self, x: f32, y: f32, reach: f32) -> bool {
        (x - self.x).hypot(y - self.y) <= self.r * reach
    }
}

/// A rounded button: the shoulders, Select, Start, the menu button.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pill {
    pub x: i32,
    pub y: i32,
    pub w: usize,
    pub h: usize,
}

impl Pill {
    /// Hit test with `slack` extra pixels above and below (fingers are blunt).
    fn hit(&self, x: f32, y: f32, slack: f32) -> bool {
        x >= self.x as f32
            && x < (self.x + self.w as i32) as f32
            && y >= self.y as f32 - slack
            && y < (self.y + self.h as i32) as f32 + slack
    }
}

/// The screen's arrangement for one canvas size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    pub canvas: (usize, usize),
    /// Rows at the top to keep clear, in portrait.
    pub above: usize,
    /// The game picture, always 4 to 3: its corner and size.
    pub game: (usize, usize),
    pub size: (usize, usize),
    pub dpad: Circle,
    /// Triangle, circle, cross, square.
    pub faces: [Circle; 4],
    /// L1, R1, L2, R2.
    pub shoulders: [Pill; 4],
    pub select: Pill,
    pub start: Pill,
    pub menu: Pill,
    /// The speed button: normal, x2, x4, x8.
    pub fast: Pill,
}

/// The buttons of [`Layout::faces`] and [`Layout::shoulders`].
pub const FACES: [u16; 4] = [button::TRIANGLE, button::CIRCLE, button::CROSS, button::SQUARE];
pub const SHOULDERS: [u16; 4] = [button::L1, button::R1, button::L2, button::R2];

impl Layout {
    /// In portrait the picture starts below the `top` rows, where the status
    /// bar and the camera are, with the controls under it; in landscape they
    /// are on both sides of it.
    pub fn new((cw, ch): (usize, usize), top: usize) -> Self {
        let landscape = cw > ch;
        let above = if landscape || top == 0 { 0 } else { (top + GAP).min(ch / 8) };
        let w = if landscape {
            (ch * 4 / 3).min(cw.saturating_sub(ch * 18 / 25)).max(cw / 3)
        } else {
            cw.min(ch / 2 * 4 / 3)
        };
        // Whole pairs keep the edges sharp.
        let (w, h) = (w & !3, (w & !3) * 3 / 4);
        let game = ((cw - w) / 2, if landscape { (ch - h) / 2 } else { above });

        // The area of the controls, and the width each hand has.
        let (zy, zh) = if landscape { (0, ch) } else { (above + h, ch - above - h) };
        let side = if landscape { game.0 } else { cw / 2 } as f32;
        let (zy, zh, wide) = (zy as f32, zh as f32, cw as f32);
        let dpad_r = (zh * 0.19).min(side / 2.3);
        let r = (zh * 0.08).min(side / 5.5);
        let cy = zy + zh * if landscape { 0.62 } else { 0.56 };
        let dpad = Circle { x: side / 2.0, y: cy, r: dpad_r };
        let middle = wide - side / 2.0;
        let faces = [(0.0, -1.0), (1.0, 0.0), (0.0, 1.0), (-1.0, 0.0)]
            .map(|(dx, dy)| Circle { x: middle + dx * r * 1.6, y: cy + dy * r * 1.6, r });

        // Two pills fit beside each other in each half.
        let gap = (side * 0.04).max(3.0);
        let pw = (side - 3.0 * gap) / 2.0;
        let ph = r * 0.9;
        let pill = |x: f32, y: f32, h: f32| Pill { x: x as i32, y: y as i32, w: pw as usize, h: h as usize };
        // Speed top left and menu top right, the shoulders in a row under
        // them, the second ones at the outer edges.
        let row = zy + gap;
        let shoulder_row = row + ph * 1.35;
        let (outer, inner) = (gap, gap * 2.0 + pw);
        let right = |x: f32| wide - x - pw;
        let tall = ph * 1.3;
        let shoulders = [
            pill(inner, shoulder_row, tall),
            pill(right(inner), shoulder_row, tall),
            pill(outer, shoulder_row, tall),
            pill(right(outer), shoulder_row, tall),
        ];
        let bottom = zy + zh - gap * 1.5 - ph;
        let bottom = if landscape { bottom } else { bottom.min(cy + dpad_r + zh * 0.12) };
        let (select, start) = if landscape {
            (pill(dpad.x - pw / 2.0, bottom, ph), pill(middle - pw / 2.0, bottom, ph))
        } else {
            (pill(wide / 2.0 - gap / 2.0 - pw, bottom, ph), pill(wide / 2.0 + gap / 2.0, bottom, ph))
        };
        Layout {
            canvas: (cw, ch),
            above,
            game,
            size: (w, h),
            dpad,
            faces,
            shoulders,
            select,
            start,
            menu: pill(right(outer), row, ph),
            fast: pill(outer, row, ph),
        }
    }

    /// The buttons a finger at (x, y) presses.
    pub fn buttons_at(&self, x: f32, y: f32) -> u16 {
        let mut pressed = 0;
        if self.dpad.reaches(x, y, 1.3) {
            let (dx, dy) = (x - self.dpad.x, y - self.dpad.y);
            // A small dead centre; otherwise eight directions, a diagonal
            // when the finger is well off both axes.
            if dx.hypot(dy) > self.dpad.r * 0.18 {
                let (ax, ay) = (dx.abs(), dy.abs());
                if ax > ay * 0.45 {
                    pressed |= if dx > 0.0 { button::RIGHT } else { button::LEFT };
                }
                if ay > ax * 0.45 {
                    pressed |= if dy > 0.0 { button::DOWN } else { button::UP };
                }
            }
        }
        // Neighbours reach far enough that a finger between them presses both.
        for (c, bit) in self.faces.iter().zip(FACES) {
            if c.reaches(x, y, 1.25) {
                pressed |= bit;
            }
        }
        for (p, bit) in self.shoulders.iter().zip(SHOULDERS) {
            // Room below only: above them is the menu.
            if p.hit(x, y, 0.0) || p.hit(x, y - p.h as f32 * 0.3, 0.0) {
                pressed |= bit;
            }
        }
        for (p, bit) in [(self.select, button::SELECT), (self.start, button::START)] {
            if p.hit(x, y, p.h as f32 * 0.3) {
                pressed |= bit;
            }
        }
        pressed
    }

    /// Where the left stick is with a finger at (x, y): 0 to 255 along both
    /// axes. The D-pad is the stick while the sticks are on.
    pub fn stick_at(&self, x: f32, y: f32) -> Option<[u8; 2]> {
        let d = self.dpad;
        d.reaches(x, y, 1.3).then(|| {
            let along = |v: f32| (128.0 + v / (d.r * 0.8) * 127.0).clamp(0.0, 255.0) as u8;
            [along(x - d.x), along(y - d.y)]
        })
    }

    pub fn on_menu(&self, x: f32, y: f32) -> bool {
        self.menu.hit(x, y, self.menu.h as f32 * 0.15)
    }

    pub fn on_fast(&self, x: f32, y: f32) -> bool {
        self.fast.hit(x, y, self.fast.h as f32 * 0.15)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREENS: [(usize, usize); 9] = [
        (2400, 1080), (1080, 2400), (1280, 800), (800, 1280), (2560, 1600), (1920, 1080), (2340, 1080), (2960, 1440),
        (720, 1600),
    ];

    fn layouts() -> impl Iterator<Item = (String, Layout)> {
        SCREENS.into_iter().flat_map(|(w, h)| {
            [0, 60].map(|top| (format!("{w}x{h}, {top}"), Layout::new(canvas_size(w, h), top)))
        })
    }

    #[test]
    fn the_canvas_is_the_screen_divided_evenly() {
        assert_eq!(canvas_size(2400, 1080), (1200, 540));
        assert_eq!(canvas_size(1080, 2400), (540, 1200));
        assert_eq!(canvas_size(1280, 800), (1280, 800));
        assert_eq!(canvas_size(100, 100), (320, 320));
        Layout::new((320, 320), 0);
    }

    #[test]
    fn everything_fits_and_nothing_overlaps() {
        for (at, l) in layouts() {
            let ((cw, ch), (gx, gy), (w, h)) = (l.canvas, l.game, l.size);
            assert!(gx + w <= cw && gy + h <= ch, "{at}");
            assert_eq!(w * 3, h * 4, "{at}");
            let picture = (gx as f32, gy as f32, (gx + w) as f32, (gy + h) as f32);
            let mut pills = vec![l.select, l.start, l.menu, l.fast];
            pills.extend(l.shoulders);
            let mut boxes: Vec<_> = pills
                .iter()
                .map(|p| (p.x as f32, p.y as f32, (p.x + p.w as i32) as f32, (p.y + p.h as i32) as f32))
                .collect();
            for p in &boxes {
                assert!(p.0 >= 0.0 && p.1 >= 0.0 && p.2 <= cw as f32 && p.3 <= ch as f32, "{at} {p:?}");
            }
            boxes.push(picture);
            let mut discs = vec![l.dpad];
            discs.extend(l.faces);
            for (i, p) in boxes.iter().enumerate() {
                for q in &boxes[i + 1..] {
                    assert!(p.2 <= q.0 || q.2 <= p.0 || p.3 <= q.1 || q.3 <= p.1, "{at}: {p:?} on {q:?}");
                }
                for c in &discs {
                    let near = (c.x - c.x.clamp(p.0, p.2)).hypot(c.y - c.y.clamp(p.1, p.3));
                    assert!(near >= c.r - 0.5, "{at}: {p:?} on {c:?}");
                }
            }
            for (i, c) in discs.iter().enumerate() {
                assert!(c.x - c.r >= 0.0 && c.x + c.r <= cw as f32 && c.y + c.r <= ch as f32, "{at} {c:?}");
                for d in &discs[i + 1..] {
                    assert!((c.x - d.x).hypot(c.y - d.y) >= c.r + d.r, "{at}: {c:?} on {d:?}");
                }
            }
        }
    }

    #[test]
    fn in_portrait_the_picture_stays_below_the_status_bar() {
        let (without, with) = (Layout::new((540, 1200), 0), Layout::new((540, 1200), 60));
        assert_eq!((without.game.1, with.game.1), (0, 60 + GAP));
        assert_eq!(with.size, (540, 405));
        assert_eq!(Layout::new((1200, 540), 60), Layout::new((1200, 540), 0), "no bar over it on its side");
        // Nonsense from the system does not push it off the screen.
        assert!(Layout::new((540, 1200), 5000).game.1 <= 150);
    }

    #[test]
    fn touches_press_the_right_buttons() {
        for (at, l) in layouts() {
            let d = l.dpad;
            assert_eq!(l.buttons_at(d.x, d.y), 0, "dead centre");
            assert_eq!(l.buttons_at(d.x + d.r * 0.8, d.y), button::RIGHT);
            assert_eq!(l.buttons_at(d.x - d.r * 0.6, d.y + d.r * 0.6), button::LEFT | button::DOWN);
            for (c, bit) in l.faces.iter().zip(FACES) {
                assert_eq!(l.buttons_at(c.x, c.y), bit, "{at}");
            }
            let [t, c, ..] = l.faces;
            assert_eq!(l.buttons_at((t.x + c.x) / 2.0, (t.y + c.y) / 2.0), button::TRIANGLE | button::CIRCLE);
            let middle = |p: Pill| ((p.x + p.w as i32 / 2) as f32, (p.y + p.h as i32 / 2) as f32);
            for (p, bit) in l.shoulders.into_iter().zip(SHOULDERS).chain([(l.select, button::SELECT), (l.start, button::START)]) {
                let (x, y) = middle(p);
                assert_eq!(l.buttons_at(x, y), bit, "{at}");
                assert!(!l.on_menu(x, y) && !l.on_fast(x, y));
            }
            for p in [l.menu, l.fast] {
                let (x, y) = middle(p);
                assert_eq!(l.buttons_at(x, y), 0, "{at}");
            }
            assert!(l.on_menu(middle(l.menu).0, middle(l.menu).1) && l.on_fast(middle(l.fast).0, middle(l.fast).1));
            assert_eq!(l.buttons_at((l.game.0 + l.size.0 / 2) as f32, (l.game.1 + l.size.1 / 2) as f32), 0);
        }
    }

    #[test]
    fn the_d_pad_can_be_a_stick() {
        let l = Layout::new((1200, 540), 0);
        let d = l.dpad;
        assert_eq!(l.stick_at(d.x, d.y), Some([128, 128]));
        assert_eq!(l.stick_at(d.x + d.r, d.y - d.r * 0.4), Some([255, 64]));
        assert_eq!(l.stick_at(d.x + d.r * 2.0, d.y), None);
    }
}
