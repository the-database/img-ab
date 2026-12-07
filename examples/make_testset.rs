//! Writes a synthetic comparison set for manual testing:
//! `cargo run --release --example make_testset -- <out dir>`
use image::{ImageBuffer, Luma, Rgb, Rgba};
use std::path::Path;

fn pattern(x: u32, y: u32, w: u32, h: u32, f: u32) -> [u8; 3] {
    let fx = x as f32 / w as f32;
    let fy = y as f32 / h as f32;
    let checker = ((x / 16 + y / 16 + f) % 2) as u8 * 40;
    [(fx * 215.0) as u8 + checker, (fy * 215.0) as u8, ((f * 20) % 200) as u8 + checker]
}

fn main() {
    let out = std::env::args().nth(1).expect("out dir");
    let out = Path::new(&out);
    for d in ["base", "up4x", "gray", "deep16", "alpha", "slowpics"] {
        std::fs::create_dir_all(out.join(d)).unwrap();
    }
    for f in 1..=12u32 {
        let name = format!("frame_{f:03}.png");
        let base = ImageBuffer::from_fn(480, 270, |x, y| Rgb(pattern(x, y, 480, 270, f)));
        base.save(out.join("base").join(&name)).unwrap();
        if f != 5 {
            let up = ImageBuffer::from_fn(1920, 1080, |x, y| {
                let p = pattern(x / 4, y / 4, 480, 270, f);
                Rgb([p[0].saturating_add(((x + y) % 3) as u8), p[1], p[2]])
            });
            up.save(out.join("up4x").join(&name)).unwrap();
        }
        if f != 9 {
            let g = ImageBuffer::from_fn(1920, 1080, |x, y| {
                let p = pattern(x / 4, y / 4, 480, 270, f);
                Luma([((p[0] as u32 + p[1] as u32 + p[2] as u32) / 3) as u8])
            });
            g.save(out.join("gray").join(&name)).unwrap();
        }
        if f <= 3 {
            let d = ImageBuffer::from_fn(960, 540, |x, y| {
                Rgb([(x * 65535 / 960) as u16, (y * 65535 / 540) as u16, (f * 9000) as u16])
            });
            d.save(out.join("deep16").join(&name)).unwrap();
        }
        let a = ImageBuffer::from_fn(480, 270, |x, y| {
            let p = pattern(x, y, 480, 270, f);
            let dx = x as f32 - 240.0;
            let dy = y as f32 - 135.0;
            let alpha = if (dx * dx + dy * dy).sqrt() < 90.0 { 0 } else { 255 };
            Rgba([p[0], p[1], p[2], alpha])
        });
        a.save(out.join("alpha").join(&name)).unwrap();
    }
    std::fs::write(out.join("up4x").join("frame_007.png"), b"not really a png").unwrap();
    let up = ImageBuffer::from_fn(1920, 1080, |x, y| Rgb(pattern(x / 4, y / 4, 480, 270, 13)));
    up.save(out.join("up4x").join("frame_013.png")).unwrap();
    let frames = [("00_00.792 _ 19_", ["B", "P", "B"]), ("00_01.500 _ 36_", ["I", "I", "P"]), ("00_02.250 _ 54_", ["P", "B", "B"])];
    for (i, (prefix, types)) in frames.iter().enumerate() {
        for (s, src) in ["FFF", "GGG", "HHH"].iter().enumerate() {
            if i == 2 && s == 2 {
                continue;
            }
            let img = ImageBuffer::from_fn(640, 360, |x, y| {
                let p = pattern(x, y, 640, 360, i as u32 * 3 + s as u32);
                Rgb([p[0], p[1].saturating_add(s as u8 * 30), p[2]])
            });
            img.save(out.join("slowpics").join(format!("{prefix}({}) {src}.png", types[s]))).unwrap();
        }
    }
    println!("wrote {}", out.display());
}
