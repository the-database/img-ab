//! Live folder refresh: images that appear, change or vanish in a compared
//! folder (an upscaler still writing its outputs, say) show up on their own.

use std::path::PathBuf;

use crossbeam_channel::Receiver;
use notify::{RecursiveMode, Watcher};

pub struct FolderWatch {
    _watcher: notify::RecommendedWatcher,
    pub dirs: Vec<PathBuf>,
    pub rx: Receiver<PathBuf>,
}

pub fn watch(dirs: &[PathBuf], ctx: eframe::egui::Context) -> Option<FolderWatch> {
    let (tx, rx) = crossbeam_channel::unbounded();
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        let Ok(ev) = res else { return };
        if matches!(ev.kind, notify::EventKind::Access(_)) {
            return;
        }
        let mut any = false;
        for p in ev.paths {
            if crate::scan::is_image(&p) {
                let _ = tx.send(p);
                any = true;
            }
        }
        if any {
            ctx.request_repaint();
        }
    })
    .ok()?;
    for d in dirs {
        let _ = watcher.watch(d, RecursiveMode::NonRecursive);
    }
    Some(FolderWatch { _watcher: watcher, dirs: dirs.to_vec(), rx })
}
