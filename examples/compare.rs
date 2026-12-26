//! `compare OURS.png CONSOLE.png [DIFF.png]`: how far a picture of the video
//! memory is from one that a console made. Colours count as 15 bits.

use std::fs::File;
use std::io::{BufReader, BufWriter};

fn load(path: &str) -> (u32, u32, Vec<[u8; 3]>) {
    let mut d = png::Decoder::new(BufReader::new(File::open(path).expect(path)));
    d.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut r = d.read_info().expect(path);
    let mut data = vec![0; r.output_buffer_size().expect("a size")];
    let info = r.next_frame(&mut data).expect(path);
    let n = info.color_type.samples();
    let rgb = data[..info.buffer_size()].chunks(n).map(|p| if n < 3 { [p[0] >> 3; 3] } else { [p[0] >> 3, p[1] >> 3, p[2] >> 3] });
    (info.width, info.height, rgb.collect())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let ((w, h, a), (w2, h2, b)) = (load(&args[0]), load(&args[1]));
    if (w, h) != (w2, h2) {
        println!("sizes differ: {w}x{h} and {w2}x{h2}");
        return;
    }
    let (mut count, mut most, mut first) = (0, 0, None);
    if std::env::var_os("BYTES").is_some() {
        // The picture holds 24-bit colours: compare those. The top bit of
        // every second byte is not in the file.
        let bytes = |v: &[[u8; 3]]| -> Vec<u8> {
            v.iter().flat_map(|p| (p[0] as u16 | (p[1] as u16) << 5 | (p[2] as u16) << 10).to_le_bytes()).collect()
        };
        let mut counts = [[0u32; 9]; 3];
        for (p, q) in a.chunks(w as usize).zip(b.chunks(w as usize)).take(240) {
            for (i, (x, y)) in bytes(p).into_iter().zip(bytes(q)).enumerate().take(960) {
                let bits = 7 + (i as u32 + 1) % 2;
                let d = (x.wrapping_sub(y) << (8 - bits)) as i8 >> (8 - bits);
                counts[i % 3][(d.clamp(-4, 4) + 4) as usize] += 1;
            }
        }
        println!("ours less the console's, -4 to 4: red {:?} green {:?} blue {:?}", counts[0], counts[1], counts[2]);
        return;
    }
    let mut lean = [[0u32; 2]; 3];
    let mut diff = Vec::with_capacity(a.len() * 3);
    for (i, (p, q)) in a.iter().zip(&b).enumerate() {
        let d: [u8; 3] = std::array::from_fn(|k| p[k].abs_diff(q[k]));
        if d != [0; 3] {
            count += 1;
            most = most.max(*d.iter().max().unwrap());
            first.get_or_insert((i as u32 % w, i as u32 / w, *p, *q));
        }
        for k in 0..3 {
            if d[k] != 0 {
                lean[k][(p[k] > q[k]) as usize] += 1;
            }
        }
        diff.extend(d.map(|v| if v == 0 { 0 } else { 80 + v * 5 }));
    }
    println!("{count} pixels differ, by {most} of 31 at most; first (x, y, ours, console): {first:?}; red, green, blue [too low, too high]: {lean:?}");
    if let Some(path) = args.get(2) {
        let mut out = png::Encoder::new(BufWriter::new(File::create(path).expect(path)), w, h);
        out.set_color(png::ColorType::Rgb);
        out.write_header().unwrap().write_image_data(&diff).unwrap();
    }
}
