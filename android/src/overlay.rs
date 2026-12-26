//! Drawing the screen: the game picture and the touch controls on top of
//! the shared UI framebuffer.

use ezps::fb::{Framebuffer, Rgb};
use ezps::sio::button as key;
use ezps::ui::draw;

use crate::layout::{Circle, FACES, Layout, Pill, SHOULDERS};

/// Mix `rgb` over `px` with `alpha` (0-255).
#[inline]
fn blend(px: &mut Rgb, rgb: Rgb, alpha: u32) {
    let mix = |shift: u32| {
        let (s, d) = ((rgb >> shift) & 0xff, (*px >> shift) & 0xff);
        ((s * alpha + d * (255 - alpha)) / 255) << shift
    };
    *px = mix(16) | mix(8) | mix(0);
}

/// A filled, softly edged disc.
pub fn disc(fb: &mut Framebuffer, c: Circle, rgb: Rgb, alpha: u32) {
    capsule(fb, c.x, c.x, c.y, c.r, rgb, alpha);
}

/// Every point within `r` of the line from (`ax`, `y`) to (`bx`, `y`), in
/// one pass so no pixel is blended twice.
fn capsule(fb: &mut Framebuffer, ax: f32, bx: f32, cy: f32, r: f32, rgb: Rgb, alpha: u32) {
    let (w, h) = (fb.width() as i32, fb.height() as i32);
    let (x0, x1) = (((ax - r).floor() as i32).max(0), ((bx + r).ceil() as i32).min(w - 1));
    let (y0, y1) = (((cy - r).floor() as i32).max(0), ((cy + r).ceil() as i32).min(h - 1));
    let px = fb.pixels_mut();
    for y in y0..=y1 {
        for x in x0..=x1 {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            let d = ((fx - fx.clamp(ax, bx)).hypot(fy - cy) - r).clamp(-1.0, 0.0);
            // d is -1 inside, 0 at the edge: one pixel of anti-aliasing.
            let a = (alpha as f32 * -d) as u32;
            if a > 0 {
                blend(&mut px[(y * w + x) as usize], rgb, a);
            }
        }
    }
}

/// A rounded rectangle with a centred label.
fn pill(fb: &mut Framebuffer, p: Pill, label: &str, lit: bool) {
    let r = p.h as f32 / 2.0;
    // Lit: the accent blue, solid enough for the white label to read.
    let (fill, alpha) = if lit { (0x3a_7b_d5, 220) } else { (0xc8_cc_d8, 70) };
    capsule(fb, p.x as f32 + r, (p.x + p.w as i32) as f32 - r, p.y as f32 + r, r, fill, alpha);
    let scale = if p.h >= 22 && draw::text_width(label, 2) + 4 <= p.w { 2 } else { 1 };
    let tw = draw::text_width(label, scale) as i32;
    let th = draw::line_height(scale) as i32;
    draw::text(fb, p.x + (p.w as i32 - tw) / 2, p.y + (p.h as i32 - th) / 2 + scale as i32, label, 0xf4_f6_fa, scale);
}

/// A translucent rectangle (no anti-aliasing needed on straight edges).
fn band(fb: &mut Framebuffer, x: i32, y: i32, w: usize, h: usize, rgb: Rgb, alpha: u32) {
    let fw = fb.width() as i32;
    let fh = fb.height() as i32;
    let px = fb.pixels_mut();
    for yy in y.max(0)..(y + h as i32).min(fh) {
        for xx in x.max(0)..(x + w as i32).min(fw) {
            blend(&mut px[(yy * fw + xx) as usize], rgb, alpha);
        }
    }
}

/// The D-pad: a disc with a cross, the pressed arms lit.
fn dpad(fb: &mut Framebuffer, c: Circle, pressed: u16) {
    disc(fb, c, 0xc8_cc_d8, 45);
    let arm = c.r * 0.34;
    let reach = c.r * 0.86;
    let base = 0xd8_dc_e6;
    // Horizontal and vertical bars of the cross.
    band(fb, (c.x - reach) as i32, (c.y - arm) as i32, (2.0 * reach) as usize, (2.0 * arm) as usize, base, 60);
    band(fb, (c.x - arm) as i32, (c.y - reach) as i32, (2.0 * arm) as usize, (reach - arm) as usize, base, 60);
    band(fb, (c.x - arm) as i32, (c.y + arm) as i32, (2.0 * arm) as usize, (reach - arm) as usize, base, 60);
    let lit = 0xff_ff_ff;
    let arms = [
        (key::UP, (c.x - arm, c.y - reach, 2.0 * arm, reach - arm)),
        (key::DOWN, (c.x - arm, c.y + arm, 2.0 * arm, reach - arm)),
        (key::LEFT, (c.x - reach, c.y - arm, reach - arm, 2.0 * arm)),
        (key::RIGHT, (c.x + arm, c.y - arm, reach - arm, 2.0 * arm)),
    ];
    for (bit, (x, y, w, h)) in arms {
        if pressed & bit != 0 {
            band(fb, x as i32, y as i32, w as usize, h as usize, lit, 120);
        }
    }
}

/// The D-pad as a stick: a ring, and the knob where the finger holds it.
fn stick(fb: &mut Framebuffer, c: Circle, at: [u8; 2]) {
    disc(fb, c, 0xc8_cc_d8, 45);
    let along = |v: u8| (v as f32 - 128.0) / 128.0 * c.r * 0.55;
    let held = at != [128, 128];
    disc(fb, Circle { x: c.x + along(at[0]), y: c.y + along(at[1]), r: c.r * 0.42 }, 0xe4_e8_f0, if held { 200 } else { 110 });
}

/// A line of the marks on the face buttons.
fn stroke(fb: &mut Framebuffer, (ax, ay): (f32, f32), (bx, by): (f32, f32), width: f32, rgb: Rgb) {
    let steps = (bx - ax).hypot(by - ay).ceil().max(1.0);
    for i in 0..=steps as i32 {
        let t = i as f32 / steps;
        let (x, y) = (ax + (bx - ax) * t, ay + (by - ay) * t);
        draw::fill(fb, (x - width / 2.0) as i32, (y - width / 2.0) as i32, width as usize, width as usize, rgb);
    }
}

/// A round face button with its mark.
fn face(fb: &mut Framebuffer, c: Circle, which: usize, lit: bool) {
    let rgb = [0x3f_b8_9a, 0xe0_5a_5a, 0x6a_90_e0, 0xd0_78_b8][which];
    disc(fb, c, if lit { rgb } else { 0x0050_5664 }, if lit { 235 } else { 150 });
    let ink = if lit { 0xff_ff_ff } else { rgb };
    let (r, width) = (c.r * 0.45, (c.r * 0.12).max(2.0));
    let points: Vec<(f32, f32)> = match which {
        0 => vec![(0.0, -1.0), (0.95, 0.7), (-0.95, 0.7), (0.0, -1.0)],
        1 => (0..=24).map(|i| (i as f32 / 24.0 * std::f32::consts::TAU).sin_cos()).collect(),
        2 => vec![(-0.8, -0.8), (0.8, 0.8), (0.0, 0.0), (0.8, -0.8), (-0.8, 0.8)],
        _ => vec![(-0.8, -0.8), (0.8, -0.8), (0.8, 0.8), (-0.8, 0.8), (-0.8, -0.8)],
    };
    for line in points.windows(2) {
        let at = |(x, y): (f32, f32)| (c.x + x * r, c.y + y * r);
        stroke(fb, at(line[0]), at(line[1]), width, ink);
    }
}

/// The touch controls. `held` is the left stick when the sticks are on, and
/// `speed` the fast-forward speed (1 = normal).
pub fn controls(fb: &mut Framebuffer, l: &Layout, pressed: u16, held: Option<[u8; 2]>, speed: u32) {
    match held {
        Some(at) => stick(fb, l.dpad, at),
        None => dpad(fb, l.dpad, pressed),
    }
    for (i, c) in l.faces.into_iter().enumerate() {
        face(fb, c, i, pressed & FACES[i] != 0);
    }
    for ((p, bit), name) in l.shoulders.into_iter().zip(SHOULDERS).zip(["L1", "R1", "L2", "R2"]) {
        pill(fb, p, name, pressed & bit != 0);
    }
    pill(fb, l.select, "SELECT", pressed & key::SELECT != 0);
    pill(fb, l.start, "START", pressed & key::START != 0);
    pill(fb, l.menu, "MENU", false);
    let fast = if speed > 1 { format!(">> x{speed}") } else { ">>".to_string() };
    pill(fb, l.fast, &fast, speed > 1);
}

/// Copy the fitted picture to its place.
pub fn picture(fb: &mut Framebuffer, l: &Layout, src: &[Rgb]) {
    let ((gx, gy), (w, _), fw) = (l.game, l.size, fb.width());
    for (out, line) in fb.pixels_mut()[gy * fw..].chunks_exact_mut(fw).zip(src.chunks_exact(w)) {
        out[gx..gx + w].copy_from_slice(line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_disc_covers_its_centre_and_not_its_corners() {
        let mut fb = Framebuffer::new(40, 40);
        disc(&mut fb, Circle { x: 20.0, y: 20.0, r: 10.0 }, 0xff_ff_ff, 255);
        assert_eq!(fb.pixel(20, 20), 0xff_ff_ff);
        assert_eq!(fb.pixel(11, 11), 0);
        assert_eq!(fb.pixel(0, 0), 0);
    }

    #[test]
    fn blending_mixes_by_alpha() {
        let mut p = 0x00_00_00;
        blend(&mut p, 0xff_80_00, 255);
        assert_eq!(p, 0xff_80_00);
        let mut p = 0x00_00_00;
        blend(&mut p, 0xff_ff_ff, 128);
        assert_eq!(p, 0x80_80_80);
    }

    #[test]
    fn controls_and_picture_draw_on_every_layout() {
        for (w, h) in [(1200, 540), (540, 1200), (1280, 800)] {
            let l = Layout::new((w, h), 30);
            let mut fb = Framebuffer::new(w, h);
            picture(&mut fb, &l, &vec![0x12_34_56; l.size.0 * l.size.1]);
            controls(&mut fb, &l, 0xffff, None, 8);
            controls(&mut fb, &l, 0, Some([0, 255]), 1);
            let count = fb.as_u32_slice().iter().filter(|&&p| p == 0x12_34_56).count();
            assert_eq!(count, l.size.0 * l.size.1, "the controls leave the picture alone");
            assert_ne!(fb.pixel(l.faces[0].x as usize, l.faces[0].y as usize), 0);
        }
    }
}
