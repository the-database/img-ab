//! Background decoding. Jobs run on a small pool; a job whose image is no
//! longer wanted (the user has moved on) is skipped before it starts.

use std::collections::HashSet;
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crossbeam_channel::{Receiver, Sender};
use half::f16;
use half::slice::HalfFloatSliceExt;
use image::{DynamicImage, ImageDecoder, ImageReader};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GpuFormat {
    /// One channel: 8-bit gray images (most upscaled manga) cost a quarter.
    R8,
    Rgba8,
    Rgba16F,
}

/// Decoded pixels at their original precision, for the pixel readout and
/// the clipboard.
pub enum CpuPixels {
    Gray8(Vec<u8>),
    Rgba8(Vec<u8>),
    Rgba16(Vec<u16>),
    Rgba32F(Vec<f32>),
}

#[derive(Clone, Copy, Debug)]
pub enum PixelValue {
    U8([u8; 4]),
    U16([u16; 4]),
    F32([f32; 4]),
}

impl PixelValue {
    pub fn format(&self, alpha: bool) -> String {
        let n = if alpha { 4 } else { 3 };
        match self {
            PixelValue::U8(v) => v[..n].iter().map(|x| x.to_string()).collect::<Vec<_>>().join(", "),
            PixelValue::U16(v) => v[..n].iter().map(|x| x.to_string()).collect::<Vec<_>>().join(", "),
            PixelValue::F32(v) => v[..n].iter().map(|x| format!("{x:.4}")).collect::<Vec<_>>().join(", "),
        }
    }
}

pub struct Decoded {
    pub width: u32,
    pub height: u32,
    /// Kept only while the image is in the comparison on screen; dropped once
    /// uploaded otherwise, since the GPU texture is what is drawn. `decode`
    /// brings them back when needed.
    pub pixels: Option<CpuPixels>,
    pub gpu_format: GpuFormat,
    /// Upload bytes when they differ from `pixels` (16-bit and float images).
    pub gpu_bytes: Option<Vec<u8>>,
    pub color: &'static str,
    pub has_alpha: bool,
    pub file_size: u64,
    pub decode_ms: f32,
}

impl Decoded {
    pub fn upload_bytes(&self) -> &[u8] {
        match (&self.gpu_bytes, &self.pixels) {
            (Some(b), _) => b,
            (None, Some(CpuPixels::Rgba8(p))) | (None, Some(CpuPixels::Gray8(p))) => p,
            _ => &[],
        }
    }

    pub fn cpu_bytes(&self) -> u64 {
        match &self.pixels {
            None => 0,
            Some(CpuPixels::Rgba8(v) | CpuPixels::Gray8(v)) => v.len() as u64,
            Some(CpuPixels::Rgba16(v)) => v.len() as u64 * 2,
            Some(CpuPixels::Rgba32F(v)) => v.len() as u64 * 4,
        }
    }

    /// The value at (x, y), or None outside the image or while the pixels
    /// are not in memory.
    pub fn pixel(&self, x: u32, y: u32) -> Option<PixelValue> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let px = y as usize * self.width as usize + x as usize;
        let i = px * 4;
        Some(match self.pixels.as_ref()? {
            CpuPixels::Gray8(v) => PixelValue::U8([v[px], v[px], v[px], 255]),
            CpuPixels::Rgba8(v) => PixelValue::U8([v[i], v[i + 1], v[i + 2], v[i + 3]]),
            CpuPixels::Rgba16(v) => PixelValue::U16([v[i], v[i + 1], v[i + 2], v[i + 3]]),
            CpuPixels::Rgba32F(v) => PixelValue::F32([v[i], v[i + 1], v[i + 2], v[i + 3]]),
        })
    }

    /// 8-bit RGBA copy, for the clipboard; None while the pixels are not in
    /// memory.
    pub fn to_rgba8(&self) -> Option<Vec<u8>> {
        Some(match self.pixels.as_ref()? {
            CpuPixels::Rgba8(v) => v.clone(),
            CpuPixels::Gray8(v) => v.iter().flat_map(|&g| [g, g, g, 255]).collect(),
            CpuPixels::Rgba16(v) => v.iter().map(|&x| ((x as u32 + 128) / 257) as u8).collect(),
            CpuPixels::Rgba32F(v) => v.iter().map(|&x| (x.clamp(0.0, 1.0) * 255.0 + 0.5) as u8).collect(),
        })
    }
}

/// Images decoded before the app is up: the first comparison, started while
/// the window and the GPU are set up.
pub struct Predecode {
    pub rx: Receiver<(PathBuf, LoadResult)>,
    pub paths: HashSet<PathBuf>,
}

impl Predecode {
    pub fn start(paths: Vec<PathBuf>, ctx: Arc<std::sync::OnceLock<eframe::egui::Context>>) -> Self {
        let (tx, rx) = crossbeam_channel::unbounded();
        for p in &paths {
            let (p, tx, ctx) = (p.clone(), tx.clone(), ctx.clone());
            std::thread::spawn(move || {
                let r = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| decode(&p))) {
                    Ok(Ok(d)) => LoadResult::Done(Box::new(d)),
                    Ok(Err(e)) => LoadResult::Failed(e),
                    Err(_) => LoadResult::Failed("the decoder crashed on this file".into()),
                };
                let _ = tx.send((p, r));
                if let Some(ctx) = ctx.get() {
                    ctx.request_repaint();
                }
            });
        }
        Predecode { rx, paths: paths.into_iter().collect() }
    }
}

pub enum LoadResult {
    Done(Box<Decoded>),
    Failed(String),
    Skipped,
}

pub struct Loader {
    pool: rayon::ThreadPool,
    tx: Sender<(PathBuf, LoadResult)>,
    rx: Receiver<(PathBuf, LoadResult)>,
    wanted: Arc<Mutex<HashSet<PathBuf>>>,
    inflight: HashSet<PathBuf>,
    ctx: eframe::egui::Context,
}

impl Loader {
    pub fn new(ctx: eframe::egui::Context) -> Self {
        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(2, 8);
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .thread_name(|i| format!("decode-{i}"))
            .build()
            .expect("decode pool");
        let (tx, rx) = crossbeam_channel::unbounded();
        Loader { pool, tx, rx, wanted: Default::default(), inflight: HashSet::new(), ctx }
    }

    pub fn ctx(&self) -> eframe::egui::Context {
        self.ctx.clone()
    }

    pub fn busy(&self) -> usize {
        self.inflight.len()
    }

    /// Replace the wanted set and queue what is missing, in priority order.
    pub fn want(&mut self, ordered: &[PathBuf], have: impl Fn(&Path) -> bool) {
        {
            let mut w = self.wanted.lock().unwrap();
            w.clear();
            w.extend(ordered.iter().cloned());
        }
        for p in ordered {
            if have(p) || self.inflight.contains(p) {
                continue;
            }
            self.inflight.insert(p.clone());
            let (p, tx, wanted, ctx) = (p.clone(), self.tx.clone(), self.wanted.clone(), self.ctx.clone());
            self.pool.spawn_fifo(move || {
                if !wanted.lock().unwrap().contains(&p) {
                    let _ = tx.send((p, LoadResult::Skipped));
                    return;
                }
                // A decoder that panics on a corrupt file fails that image only.
                let r = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| decode(&p))) {
                    Ok(Ok(d)) => LoadResult::Done(Box::new(d)),
                    Ok(Err(e)) => LoadResult::Failed(e),
                    Err(_) => LoadResult::Failed("the decoder crashed on this file".into()),
                };
                let _ = tx.send((p, r));
                ctx.request_repaint();
            });
        }
    }

    pub fn poll(&mut self) -> Vec<(PathBuf, LoadResult)> {
        let out: Vec<_> = self.rx.try_iter().collect();
        for (p, _) in &out {
            self.inflight.remove(p);
        }
        out
    }
}

pub fn decode(path: &Path) -> Result<Decoded, String> {
    let t = Instant::now();
    let file_size = std::fs::metadata(path).map(|m| m.len()).map_err(|e| e.to_string())?;
    let is_jxl = path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("jxl"));
    let img = if is_jxl {
        let f = BufReader::new(File::open(path).map_err(|e| e.to_string())?);
        let dec = jxl_oxide::integration::JxlDecoder::new(f).map_err(|e| e.to_string())?;
        DynamicImage::from_decoder(dec).map_err(|e| e.to_string())?
    } else {
        let mut reader = ImageReader::open(path).map_err(|e| e.to_string())?.with_guessed_format().map_err(|e| e.to_string())?;
        reader.no_limits();
        let mut dec = reader.into_decoder().map_err(|e| e.to_string())?;
        let orientation = dec.orientation().ok();
        let mut img = DynamicImage::from_decoder(dec).map_err(|e| e.to_string())?;
        if let Some(o) = orientation {
            img.apply_orientation(o);
        }
        img
    };
    let color = img.color();
    let has_alpha = color.has_alpha();
    let label = match color {
        image::ColorType::L8 => "Gray 8-bit",
        image::ColorType::La8 => "Gray+A 8-bit",
        image::ColorType::Rgb8 => "RGB 8-bit",
        image::ColorType::Rgba8 => "RGBA 8-bit",
        image::ColorType::L16 => "Gray 16-bit",
        image::ColorType::La16 => "Gray+A 16-bit",
        image::ColorType::Rgb16 => "RGB 16-bit",
        image::ColorType::Rgba16 => "RGBA 16-bit",
        image::ColorType::Rgb32F => "RGB float",
        image::ColorType::Rgba32F => "RGBA float",
        _ => "other",
    };
    let (width, height) = (img.width(), img.height());
    let (pixels, gpu_format, gpu_bytes) = match color {
        image::ColorType::L8 => (CpuPixels::Gray8(img.into_luma8().into_raw()), GpuFormat::R8, None),
        image::ColorType::La8 | image::ColorType::Rgb8 | image::ColorType::Rgba8 => {
            (CpuPixels::Rgba8(img.into_rgba8().into_raw()), GpuFormat::Rgba8, None)
        }
        image::ColorType::Rgb32F | image::ColorType::Rgba32F => {
            let v = img.into_rgba32f().into_raw();
            let g = to_f16_bytes(v.iter().copied());
            (CpuPixels::Rgba32F(v), GpuFormat::Rgba16F, Some(g))
        }
        _ => {
            let v = img.into_rgba16().into_raw();
            let g = to_f16_bytes(v.iter().map(|&x| x as f32 / 65535.0));
            (CpuPixels::Rgba16(v), GpuFormat::Rgba16F, Some(g))
        }
    };
    Ok(Decoded {
        width,
        height,
        pixels: Some(pixels),
        gpu_format,
        gpu_bytes,
        color: label,
        has_alpha,
        file_size,
        decode_ms: t.elapsed().as_secs_f32() * 1000.0,
    })
}

fn to_f16_bytes(src: impl Iterator<Item = f32>) -> Vec<u8> {
    let mut out: Vec<f16> = Vec::new();
    let mut buf = [0f32; 4096];
    let mut tmp = [f16::ZERO; 4096];
    let mut n = 0;
    for v in src {
        buf[n] = v;
        n += 1;
        if n == buf.len() {
            tmp.convert_from_f32_slice(&buf);
            out.extend_from_slice(&tmp);
            n = 0;
        }
    }
    tmp[..n].convert_from_f32_slice(&buf[..n]);
    out.extend_from_slice(&tmp[..n]);
    bytemuck::cast_slice::<f16, u8>(&out).to_vec()
}
