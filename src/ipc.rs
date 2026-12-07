//! Single instance: a second launch (Send To, command line) hands its paths
//! to the running window and exits.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use crossbeam_channel::Sender;
use interprocess::local_socket::{GenericNamespaced, ListenerOptions, Stream, prelude::*};

fn name() -> String {
    let user = std::env::var("USERNAME").or_else(|_| std::env::var("USER")).unwrap_or_default();
    format!("img-ab-rs-{user}.sock")
}

/// Send `paths` to a running instance. Returns false when there is none.
pub fn forward(paths: &[PathBuf]) -> bool {
    let Ok(n) = name().to_ns_name::<GenericNamespaced>() else { return false };
    let Ok(mut conn) = Stream::connect(n) else { return false };
    let mut msg = String::new();
    for p in paths {
        msg.push_str(&p.to_string_lossy());
        msg.push('\n');
    }
    msg.push('\n');
    conn.write_all(msg.as_bytes()).is_ok()
}

/// Listen for other instances. Each message is a list of paths (maybe empty:
/// then the window is only brought to the front).
pub fn listen(tx: Sender<Vec<PathBuf>>, ctx: Arc<OnceLock<eframe::egui::Context>>) {
    let Ok(n) = name().to_ns_name::<GenericNamespaced>() else { return };
    let Ok(listener) = ListenerOptions::new().name(n).create_sync() else { return };
    std::thread::Builder::new()
        .name("ipc".into())
        .spawn(move || {
            for conn in listener.incoming().filter_map(Result::ok) {
                let mut paths = Vec::new();
                let mut reader = BufReader::new(conn);
                let mut line = String::new();
                while let Ok(n) = reader.read_line(&mut line) {
                    if n == 0 {
                        break;
                    }
                    let l = line.trim_end_matches(['\r', '\n']);
                    if l.is_empty() {
                        break;
                    }
                    paths.push(PathBuf::from(l));
                    line.clear();
                }
                let _ = tx.send(paths);
                if let Some(c) = ctx.get() {
                    c.request_repaint();
                }
            }
        })
        .ok();
}
