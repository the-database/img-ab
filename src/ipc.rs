//! Single instance: a second launch (Send To, command line) hands its paths
//! to the running window and exits.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use crossbeam_channel::Sender;
use interprocess::local_socket::{GenericNamespaced, ListenerOptions, Stream, prelude::*};

fn name() -> String {
    let user = std::env::var("USERNAME").or_else(|_| std::env::var("USER")).unwrap_or_default();
    match crate::state::data_dir_override() {
        // A test run: keep clear of the window that is in use.
        Some(_) => format!("img-ab-rs-{user}-test.sock"),
        None => format!("img-ab-rs-{user}.sock"),
    }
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
/// then the window is only brought to the front). With `wait`, keep trying for
/// a while if another instance still holds the name (one that is closing after
/// a self-update).
pub fn listen(tx: Sender<Vec<PathBuf>>, ctx: Arc<OnceLock<eframe::egui::Context>>, wait: bool) {
    std::thread::Builder::new()
        .name("ipc".into())
        .spawn(move || {
            let Ok(n) = name().to_ns_name::<GenericNamespaced>() else { return };
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(if wait { 15 } else { 0 });
            let listener = loop {
                match ListenerOptions::new().name(n.borrow()).create_sync() {
                    Ok(l) => break l,
                    Err(_) if std::time::Instant::now() < deadline => std::thread::sleep(std::time::Duration::from_millis(100)),
                    Err(_) => return,
                }
            };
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
