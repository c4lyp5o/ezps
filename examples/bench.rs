//! Time per picture on programs made here; no game needed.
//!
//! `cargo run --release --example bench [PICTURES] [SCALE]` prints the best of
//! five runs for each workload. With `--features gl` and a SCALE of 2 or 4 the
//! graphics chip draws.

use std::time::Instant;

use ezps::console::Console;

/// xorshift64*: the same scene every time.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32) as u32
    }
}

/// A PlayStation program that adds up 16 KB over and over, or waits for the
/// picture to end by reading the line counter.
fn program(busy: bool) -> Vec<u8> {
    let code: &[u32] = if busy {
        &[
            0x3c08_8002, 0x3409_1000, // main: lui t0,8002h; ori t1,zero,1000h
            0x8d0a_0000, 0x2529_ffff, 0x016a_5821, 0x000b_60c0, // loop: lw t2; addiu t1,-1; addu t3,t2; sll t4,t3,3
            0x018b_6026, 0xad0c_4000, 0x1520_fff9, 0x2508_0004, // xor t4,t3; sw t4; bne t1,loop; addiu t0,4
            0x1000_fff5, 0, // b main
        ]
    } else {
        &[0x3c08_1f80, 0x8d09_1814, 0, 0x1000_fffd, 0] // read the picture chip's status for ever
    };
    let mut exe = vec![0; 0x1000];
    exe[..8].copy_from_slice(b"PS-X EXE");
    for (at, v) in [(0x10, 0x8001_0000u32), (0x18, 0x8001_0000), (0x1c, 0x800), (0x30, 0x801f_ff00)] {
        exe[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
    for (i, op) in code.iter().enumerate() {
        exe[0x800 + i * 4..][..4].copy_from_slice(&op.to_le_bytes());
    }
    exe
}

#[derive(Clone, Copy)]
enum Scene {
    None,
    /// Flat triangles.
    Flat,
    /// Triangles with a texture and light, as most games draw.
    Textured,
    /// The same, half see-through.
    Blended,
}

/// A list of 1,200 triangles of about 40 by 40 dots.
fn scene(kind: Scene) -> Vec<u32> {
    let mut random = Random(9);
    let mut list = vec![0xe300_0000, 0xe400_0000 | 239 << 10 | 319, 0xe500_0000];
    if matches!(kind, Scene::None) {
        return list;
    }
    for _ in 0..1200 {
        let (x, y) = (random.next() % 280, random.next() % 200);
        for corner in 0..3 {
            let colour = random.next() & 0x7f_7f7f;
            let at = (y + random.next() % 40) << 16 | (x + random.next() % 40);
            match kind {
                Scene::Flat if corner == 0 => list.extend([0x2000_0000 | colour, at]),
                Scene::Flat | Scene::None => list.push(at),
                Scene::Textured | Scene::Blended => {
                    let command = if corner > 0 { 0 } else if matches!(kind, Scene::Blended) { 0x3600_0000 } else { 0x3400_0000 };
                    // A palette, then an 8-bit texture page right of the screen.
                    let page = [(480 << 6) | (640 / 16), (1 << 7) | (640 / 64), 0][corner];
                    list.extend([command | colour, at, page << 16 | random.next() & 0x7f7f]);
                }
            }
        }
    }
    list
}

fn main() {
    let pictures: u64 = std::env::args().nth(1).and_then(|a| a.parse().ok()).unwrap_or(200);
    let scale: u32 = std::env::args().nth(2).and_then(|a| a.parse().ok()).unwrap_or(0);
    for (name, busy, kind) in [
        ("processor", true, Scene::None),
        ("waiting", false, Scene::None),
        ("flat", false, Scene::Flat),
        ("textured", false, Scene::Textured),
        ("see-through", false, Scene::Blended),
        ("all of it", true, Scene::Textured),
    ] {
        let mut m = Console::program(&program(busy), None).expect("the program is valid");
        let mut random = Random(77);
        m.bus.gpu.vram.fill_with(|| random.next() as u16);
        m.bus.gpu.control(0x0300_0000);
        m.accelerate(scale).expect("the graphics chip works");
        let list = scene(kind);
        let mut sound = Vec::new();
        let mut best = f64::MAX;
        for _ in 0..5 {
            let start = Instant::now();
            for _ in 0..pictures {
                for &word in &list {
                    m.bus.gpu.write(word);
                }
                m.bus.gpu.work = 0; // the program is not made to wait for it
                m.run_frame();
                m.fetch();
                sound.clear();
                m.drain_into(&mut sound);
            }
            best = best.min(start.elapsed().as_secs_f64() / pictures as f64);
        }
        assert_eq!(m.frames, pictures * 5, "{name}");
        assert!((0x8001_0000..0x8001_0040).contains(&m.cpu.pc), "{name}: the program ran away to {:x}", m.cpu.pc);
        println!("{name:12} {:7.3} ms/picture {:6.0} pictures/s", best * 1e3, 1.0 / best);
    }
}
