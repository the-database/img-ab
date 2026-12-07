//! Copies, captures and the clipboard. Slow work runs on its own thread and
//! reports back as a toast message.

use std::path::{Path, PathBuf};

use crossbeam_channel::Sender;

pub fn root() -> PathBuf {
    dirs::picture_dir()
        .or_else(|| dirs::home_dir().map(|h| h.join("Pictures")))
        .unwrap_or_else(|| PathBuf::from("."))
        .join("img-ab")
}

pub fn captures_dir() -> PathBuf {
    root().join("captures")
}

pub fn copies_dir() -> PathBuf {
    root().join("copies")
}

pub fn timestamp() -> String {
    chrono::Local::now().format("%Y%m%d%H%M%S").to_string()
}

/// Copy images to `copies/<parent folder>/<file name>`, never overwriting.
pub fn copy_images(paths: Vec<PathBuf>, toast: Sender<String>, ctx: eframe::egui::Context) {
    std::thread::spawn(move || {
        let mut ok = 0;
        let mut last_dir = None;
        let mut errors = Vec::new();
        for p in &paths {
            match copy_one(p) {
                Ok(dest) => {
                    ok += 1;
                    last_dir = dest.parent().map(Path::to_path_buf);
                }
                Err(e) => errors.push(format!("{}: {e}", p.display())),
            }
        }
        let msg = if errors.is_empty() {
            match (ok, last_dir) {
                (1, Some(d)) => format!("Copied 1 image to {}", d.display()),
                _ => format!("Copied {ok} images to {}", copies_dir().display()),
            }
        } else {
            format!("Copied {ok}, failed {}: {}", errors.len(), errors.join("; "))
        };
        let _ = toast.send(msg);
        ctx.request_repaint();
    });
}

fn copy_one(src: &Path) -> std::io::Result<PathBuf> {
    let parent = src
        .parent()
        .and_then(|p| p.file_name())
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "root".into());
    let dir = copies_dir().join(parent);
    std::fs::create_dir_all(&dir)?;
    let name = src.file_name().ok_or_else(|| std::io::Error::other("no file name"))?;
    let mut dest = dir.join(name);
    if dest.exists() {
        let stem = src.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let ext = src.extension().map(|s| format!(".{}", s.to_string_lossy())).unwrap_or_default();
        dest = dir.join(format!("{stem}_{}{ext}", timestamp()));
    }
    std::fs::copy(src, &dest)?;
    Ok(dest)
}

pub struct PngJob {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Encode and write PNGs on a background thread.
pub fn save_pngs(jobs: Vec<PngJob>, dir: PathBuf, toast: Sender<String>, ctx: eframe::egui::Context) {
    std::thread::spawn(move || {
        let n = jobs.len();
        let res: Result<(), String> = (|| {
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            for j in jobs {
                image::save_buffer(&j.path, &j.rgba, j.width, j.height, image::ExtendedColorType::Rgba8)
                    .map_err(|e| format!("{}: {e}", j.path.display()))?;
            }
            Ok(())
        })();
        let msg = match res {
            Ok(()) => format!("Saved {n} capture{} to {}", if n == 1 { "" } else { "s" }, dir.display()),
            Err(e) => format!("Capture failed: {e}"),
        };
        let _ = toast.send(msg);
        ctx.request_repaint();
    });
}

pub fn copy_to_clipboard(width: u32, height: u32, rgba: Vec<u8>, toast: Sender<String>, ctx: eframe::egui::Context) {
    std::thread::spawn(move || {
        let r = arboard::Clipboard::new().and_then(|mut c| {
            c.set_image(arboard::ImageData { width: width as usize, height: height as usize, bytes: rgba.into() })
        });
        let _ = toast.send(match r {
            Ok(()) => "Copied image to the clipboard".to_string(),
            Err(e) => format!("Clipboard failed: {e}"),
        });
        ctx.request_repaint();
    });
}

/// Show a folder (or select a file) in the system file manager.
pub fn reveal(path: &Path) {
    #[cfg(windows)]
    {
        let _ = if path.is_file() {
            std::process::Command::new("explorer").arg(format!("/select,{}", path.display())).spawn()
        } else {
            std::process::Command::new("explorer").arg(path).spawn()
        };
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg("-R").arg(path).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let dir = if path.is_file() { path.parent().unwrap_or(path) } else { path };
        let _ = std::process::Command::new("xdg-open").arg(dir).spawn();
    }
}
