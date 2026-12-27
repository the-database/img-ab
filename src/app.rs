use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender};
use eframe::egui::{self, Align2, Color32, Key, Pos2, Rect, RichText, Sense, Vec2};
use eframe::egui_wgpu;

use crate::export;
use crate::gpu::{self, Draw, Gpu, GpuImage, Params, ViewCallback};
use crate::loader::{self, Decoded, LoadResult, Loader, Predecode};
use crate::scan::{self, Grouping, Session};
use crate::state::{self, Placement, Recent};
use crate::update::{self, Update};
use crate::watch::{self, FolderWatch};

const COLOR_A: Color32 = Color32::from_rgb(70, 150, 255);
const COLOR_B: Color32 = Color32::from_rgb(255, 150, 60);
const PANEL_BG: Color32 = Color32::from_rgba_premultiplied(12, 12, 14, 215);
const BG_GRAY: f32 = 0.07;
/// Images kept after they are no longer wanted (textures plus any RAM copy),
/// so stepping back a few comparisons is instant. What is wanted now (this
/// comparison and the next and previous ones) is kept regardless.
const CACHE_BUDGET: u64 = 512 << 20;
const LIST_W: f32 = 320.0;

const SHORTCUTS: &[(&str, &str)] = &[
    ("H", "Show/hide this help"),
    ("1-9", "Select image (overlay) / left image A (slider)"),
    ("Ctrl+1-9", "Select right image B"),
    ("Left / Right", "Previous / next image A (Shift: image B)"),
    ("Space (hold)", "Show image B while held (overlay)"),
    ("Up / Down, PgUp / PgDn", "Previous / next comparison"),
    ("Home / End", "First / last comparison"),
    ("L", "Show/hide the comparison list"),
    ("M", "Change how folders are matched"),
    ("I", "Show/hide info and navigator"),
    ("A", "Toggle overlay / slider mode"),
    ("X", "Difference mode |A − B| ( [ ] change gain )"),
    ("G", "Grid mode: all images side by side"),
    ("Q", "Zoom 100% (1 image pixel = 1 screen pixel)"),
    ("W / E", "Zoom out / in"),
    ("Mouse wheel", "Zoom at cursor"),
    ("Drag", "Pan"),
    ("Double-click", "Toggle 100% / fit to window"),
    ("R / T / Z", "Fit to width / height / window"),
    ("Y", "Toggle nearest neighbor / smooth sampling"),
    ("K", "Toggle checkerboard behind transparency"),
    ("Shift (hold)", "Freeze the slider"),
    ("S", "Capture the view of every image"),
    ("Shift+S", "Export every image at full canvas size"),
    ("D / Shift+D", "Copy all images / image A to the copies folder"),
    ("Ctrl+C", "Copy image A to the clipboard"),
    ("Ctrl+O / Ctrl+Shift+O", "Open images / open folders"),
    ("F5", "Re-read folders from disk"),
    ("Delete", "Remove source A from the comparison"),
    ("F / F11", "Toggle fullscreen"),
    ("C", "Clear comparison"),
    ("Esc", "Close help, else exit"),
];

#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
enum Mode {
    Overlay,
    Slider,
    Diff,
    Grid,
}

impl Mode {
    fn label(self) -> &'static str {
        match self {
            Mode::Overlay => "Overlay",
            Mode::Slider => "Slider",
            Mode::Diff => "Difference",
            Mode::Grid => "Grid",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Fit {
    Free,
    Width,
    Height,
    Window,
}

/// How a new comparison is first shown: the last zoom the user picked.
#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
enum StartZoom {
    /// Nothing picked yet: 100% if that fits, else fit to window.
    Auto,
    Actual,
    Width,
    Height,
    Window,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct Prefs {
    show_info: bool,
    nearest: bool,
    checker: bool,
    diff_gain: f32,
    show_list: bool,
    mode: Mode,
    check_updates: bool,
    fullscreen: bool,
    start_zoom: StartZoom,
    /// The last choice between matching folders by name and by position.
    matching: Option<Grouping>,
}

/// The saved folder matching, for use before the app is up.
pub fn saved_matching() -> Option<Grouping> {
    state::read_early::<Prefs>(PREFS_KEY)?.matching
}

const PREFS_KEY: &str = "prefs";
const RECENT_KEY: &str = "recent";
/// Changes are saved this soon, so a crash doesn't lose them.
const SAVE_AFTER: Duration = Duration::from_secs(2);

impl Default for Prefs {
    fn default() -> Self {
        Prefs {
            show_info: true,
            nearest: false,
            checker: true,
            diff_gain: 4.0,
            show_list: false,
            mode: Mode::Overlay,
            check_updates: true,
            fullscreen: true,
            start_zoom: StartZoom::Auto,
            matching: None,
        }
    }
}

struct View {
    /// Target pixels per canvas unit.
    zoom: f32,
    /// Target-pixel position of canvas (0,0) relative to the view (or tile) corner.
    off: Vec2,
    fit: Fit,
}

enum Entry {
    Ready { img: Box<Decoded>, gpu: GpuImage, last: u64 },
    Failed(String),
}

enum Slot<'a> {
    Missing,
    Loading,
    Failed(&'a str),
    Ready(&'a Decoded, &'a GpuImage),
}

/// Momentum after a drag, as in the original img-ab: the view glides on by
/// 0.25 × release speed, easing out with a 342 ms time constant.
struct Coast {
    start: f64,
    base: Vec2,
    amp: Vec2,
}

const COAST_TAU: f64 = 0.342;
const COAST_AMPLITUDE: f32 = 0.25;

enum UpdateMsg {
    Checked { result: Result<Option<Update>, String>, manual: bool },
    Applied(Result<(), String>),
}

enum UpdateState {
    Idle,
    Checking,
    Available(Update),
    Downloading(Update),
}

/// After a self-update: the paths to reopen, read by `main` once the window
/// has closed, when it starts the new executable.
pub type Relaunch = Arc<Mutex<Option<Vec<PathBuf>>>>;

struct Hover {
    /// Canvas coordinates under the pointer.
    canvas: Vec2,
    /// The source shown under the pointer.
    source: usize,
}

pub struct App {
    session: Session,
    cur: usize,
    a: usize,
    b: usize,
    prefs: Prefs,
    placement: Option<Placement>,
    /// When a frame is needed for the latest change to be saved.
    save_by: Option<Instant>,
    /// Newest first. The first one is the open comparison, if there is one.
    recent: Vec<Recent>,
    view: View,
    fresh_view: bool,
    split: f32,
    show_help: bool,
    loader: Loader,
    cache: HashMap<PathBuf, Entry>,
    wanted: HashSet<PathBuf>,
    want_dirty: bool,
    tick: u64,
    toasts: Vec<(String, Instant)>,
    toast_tx: Sender<String>,
    toast_rx: Receiver<String>,
    ipc_rx: Receiver<Vec<PathBuf>>,
    render: egui_wgpu::RenderState,
    list_filter: String,
    list_scroll_to: bool,
    hover: Option<Hover>,
    space_held: bool,
    view_rect_px: Rect,
    tiles_px: Vec<Rect>,
    nav_h: f32,
    title: String,
    first_frame: bool,
    last_vp: Vec2,
    drag_hist: VecDeque<(f64, Pos2)>,
    coast: Option<Coast>,
    watch: Option<FolderWatch>,
    changed: HashSet<PathBuf>,
    changed_at: Option<Instant>,
    update: UpdateState,
    update_hidden: bool,
    update_tx: Sender<UpdateMsg>,
    update_rx: Receiver<UpdateMsg>,
    relaunch: Relaunch,
    /// Images decoded again for the pixel readout, after their RAM copy was
    /// dropped (see `Decoded::pixels`).
    pix_tx: Sender<(PathBuf, Result<Decoded, String>)>,
    pix_rx: Receiver<(PathBuf, Result<Decoded, String>)>,
    pix_inflight: HashSet<PathBuf>,
    /// Decodes started before the app was up (see `Predecode`).
    predecode: Predecode,
}

impl App {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        args: Vec<PathBuf>,
        ipc_rx: Receiver<Vec<PathBuf>>,
        relaunch: Relaunch,
        predecode: Predecode,
    ) -> Self {
        let render = cc.wgpu_render_state.clone().expect("img-ab needs the wgpu renderer");
        {
            let gpu = Gpu::new(&render.device, &render.queue, render.target_format);
            render.renderer.write().callback_resources.insert(gpu);
        }
        let prefs: Prefs = cc.storage.and_then(|s| eframe::get_value(s, PREFS_KEY)).unwrap_or_default();
        let placement = cc.storage.and_then(|s| eframe::get_value(s, state::WINDOW_KEY));
        let recent = cc.storage.and_then(|s| eframe::get_value(s, RECENT_KEY)).unwrap_or_default();
        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = Color32::from_gray(18);
        cc.egui_ctx.set_visuals(visuals);
        let (toast_tx, toast_rx) = crossbeam_channel::unbounded();
        let (update_tx, update_rx) = crossbeam_channel::unbounded();
        let (pix_tx, pix_rx) = crossbeam_channel::unbounded();
        let mut app = App {
            session: Session::from_files(Vec::new()),
            cur: 0,
            a: 0,
            b: 0,
            prefs,
            placement,
            save_by: None,
            recent,
            view: View { zoom: 1.0, off: Vec2::ZERO, fit: Fit::Window },
            fresh_view: true,
            split: 0.5,
            show_help: false,
            loader: Loader::new(cc.egui_ctx.clone()),
            cache: HashMap::new(),
            wanted: HashSet::new(),
            want_dirty: false,
            tick: 0,
            toasts: Vec::new(),
            toast_tx,
            toast_rx,
            ipc_rx,
            render,
            list_filter: String::new(),
            list_scroll_to: false,
            hover: None,
            space_held: false,
            view_rect_px: Rect::NOTHING,
            tiles_px: Vec::new(),
            nav_h: 0.0,
            title: String::new(),
            first_frame: true,
            last_vp: Vec2::ZERO,
            drag_hist: VecDeque::new(),
            coast: None,
            watch: None,
            changed: HashSet::new(),
            changed_at: None,
            update: UpdateState::Idle,
            update_hidden: false,
            update_tx,
            update_rx,
            relaunch,
            pix_tx,
            pix_rx,
            pix_inflight: HashSet::new(),
            predecode,
        };
        if app.prefs.check_updates {
            app.check_for_update(&cc.egui_ctx, false);
        }
        app.add_paths(args);
        app
    }

    // ---------- session and navigation ----------

    fn add_paths(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        match scan::add_paths(&self.session, paths, self.prefs.matching) {
            Some(s) => {
                // A drop of the other kind starts a new comparison: reset the view.
                let replaced = s.is_folders() != self.session.is_folders() || self.session.is_empty();
                let old_sources = if replaced { 0 } else { self.session.sources.len() };
                self.set_session(s, !replaced);
                self.announce(old_sources);
            }
            None => self.toast("No images found in what was dropped"),
        }
    }

    /// Note the open comparison and where it is at in the recent ones.
    fn remember(&mut self, replace_first: bool) {
        if let Some(r) = Recent::of(&self.session, self.cur, self.a, self.b) {
            state::remember(&mut self.recent, r, replace_first);
        }
    }

    fn open_recent(&mut self, r: Recent) {
        let Some(s) = r.open() else {
            self.toast(format!("Couldn't open {}: no images there any more", r.label));
            return;
        };
        self.set_session(s, false);
        let find = |name: &str| self.session.sources.iter().position(|s| s.name == name);
        if let (Some(a), Some(b)) = (find(&r.a), find(&r.b)) {
            (self.a, self.b) = (a, b);
        }
        let last = self.session.comparisons.len() - 1;
        self.cur = self.session.find_key(&r.key).unwrap_or(r.index.min(last));
        self.announce(0);
    }

    /// The recent comparisons that aren't open now, as buttons.
    fn recent_buttons(&mut self, ui: &mut egui::Ui) -> bool {
        let mut pick = None;
        for r in &self.recent[self.first_closed_recent()..] {
            let mut job = egui::text::LayoutJob::default();
            let font = egui::FontId::proportional(14.0);
            job.append(&r.label, 0.0, egui::TextFormat::simple(font.clone(), Color32::from_gray(215)));
            job.append(&r.place(), 16.0, egui::TextFormat::simple(font, Color32::from_gray(120)));
            let paths = r.paths.iter().take(12).map(|p| p.display().to_string()).collect::<Vec<_>>().join("\n");
            if ui.add(egui::Button::new(job).truncate()).on_hover_text(paths).clicked() {
                pick = Some(r.clone());
            }
        }
        let picked = pick.is_some();
        if let Some(r) = pick {
            self.open_recent(r);
        }
        picked
    }

    fn first_closed_recent(&self) -> usize {
        usize::from(!self.session.is_empty()).min(self.recent.len())
    }

    fn set_session(&mut self, s: Session, keep: bool) {
        let was_empty = self.session.is_empty();
        self.remember(true);
        let key = self.session.comparisons.get(self.cur).map(|c| c.key.clone());
        let name_a = self.session.sources.get(self.a).map(|s| s.name.clone());
        let name_b = self.session.sources.get(self.b).map(|s| s.name.clone());
        self.session = s;
        let n = self.session.comparisons.len();
        self.cur = if keep {
            key.and_then(|k| self.session.find_key(&k)).unwrap_or(self.cur.min(n.saturating_sub(1)))
        } else {
            0
        };
        let ns = self.session.sources.len();
        let find = |name: Option<String>, sources: &[scan::Source]| name.and_then(|nm| sources.iter().position(|s| s.name == nm));
        let fa = if keep { find(name_a, &self.session.sources) } else { None };
        let fb = if keep { find(name_b, &self.session.sources) } else { None };
        self.a = fa.unwrap_or(0).min(ns.saturating_sub(1));
        self.b = fb.unwrap_or(if ns > 1 { 1 } else { 0 }).min(ns.saturating_sub(1));
        if self.a == self.b && ns > 1 {
            self.b = if self.a == 0 { 1 } else { 0 };
        }
        if was_empty || !keep {
            self.fresh_view = true;
        }
        let dirs = self.session.folders.clone();
        if self.watch.as_ref().map(|w| &w.dirs) != Some(&dirs) {
            self.watch = if dirs.is_empty() { None } else { watch::watch(&dirs, self.loader.ctx()) };
        }
        self.want_dirty = true;
        self.list_scroll_to = true;
        self.remember(keep && !was_empty);
    }

    /// Say what a drop did, so adding to an open comparison is never silent.
    fn announce(&mut self, old_sources: usize) {
        let s = &self.session;
        let n = s.sources.len();
        let what = if s.is_folders() && s.grouping != Grouping::ByPrefix {
            format!("{n} folder{}", if n == 1 { "" } else { "s" })
        } else {
            format!("{n} source{}", if n == 1 { "" } else { "s" })
        };
        let cmp = s.comparisons.len();
        let mut msg = format!(
            "{what} · {cmp} comparison{} · {}",
            if cmp == 1 { "" } else { "s" },
            s.grouping.label().to_lowercase()
        );
        if old_sources > 0 && n > old_sources {
            let added: Vec<&str> = s.sources[old_sources..].iter().map(|x| x.name.as_str()).collect();
            msg = format!("Added {} to the open comparison: {msg}. Press C first to start over.", added.join(", "));
            // Warn when the new sources share nothing with the old ones.
            let shared = s.comparisons.iter().any(|c| {
                c.items[..old_sources].iter().any(|i| i.is_some()) && c.items[old_sources..].iter().any(|i| i.is_some())
            });
            if !shared {
                msg.push_str("  Warning: the added folder has no images matching the others.");
            }
        }
        self.toast(msg);
    }

    fn clear(&mut self) {
        self.set_session(Session::from_files(Vec::new()), false);
        self.cache.clear();
        self.wanted.clear();
    }

    fn go(&mut self, idx: isize) {
        let n = self.session.comparisons.len();
        if n == 0 {
            return;
        }
        let idx = idx.clamp(0, n as isize - 1) as usize;
        if idx != self.cur {
            self.cur = idx;
            self.want_dirty = true;
            self.list_scroll_to = true;
        }
    }

    fn select_a(&mut self, s: usize) {
        if s < self.session.sources.len() {
            self.a = s;
            self.want_dirty = true;
        }
    }

    fn select_b(&mut self, s: usize) {
        if s < self.session.sources.len() {
            self.b = s;
            self.want_dirty = true;
        }
    }

    fn set_grouping(&mut self, g: Grouping) {
        if matches!(g, Grouping::ByName | Grouping::ByIndex) {
            self.prefs.matching = Some(g);
        }
        if g != self.session.grouping {
            let s = self.session.regroup(g);
            self.set_session(s, true);
            self.toast(format!("Matching: {}", g.label()));
        }
    }

    fn cycle_grouping(&mut self) {
        let av = &self.session.available;
        if av.len() > 1 {
            let i = av.iter().position(|g| *g == self.session.grouping).unwrap_or(0);
            let g = av[(i + 1) % av.len()];
            self.set_grouping(g);
        }
    }

    /// The files of the comparison on screen.
    fn current_paths(&self) -> HashSet<PathBuf> {
        self.session
            .comparisons
            .get(self.cur)
            .map(|c| c.items.iter().flatten().map(|it| it.path.clone()).collect())
            .unwrap_or_default()
    }

    fn item(&self, s: usize) -> Option<&scan::Item> {
        self.session.comparisons.get(self.cur)?.items.get(s)?.as_ref()
    }

    fn slot(&self, s: usize) -> Slot<'_> {
        let Some(it) = self.item(s) else { return Slot::Missing };
        match self.cache.get(&it.path) {
            Some(Entry::Ready { img, gpu, .. }) => Slot::Ready(img, gpu),
            Some(Entry::Failed(e)) => Slot::Failed(e),
            None => Slot::Loading,
        }
    }

    /// True while any image of the current comparison is still decoding.
    fn comparison_loading(&self) -> bool {
        (0..self.session.sources.len()).any(|s| matches!(self.slot(s), Slot::Loading))
    }

    fn ready(&self, s: usize) -> Option<(&Decoded, &GpuImage)> {
        match self.slot(s) {
            Slot::Ready(d, g) => Some((d, g)),
            _ => None,
        }
    }

    /// Canvas size and the display size of every source. Images are scaled to
    /// the tallest image's height, so a 1x source lines up with a 4x output.
    fn canvas(&self) -> Option<(Vec2, Vec<Option<Vec2>>)> {
        let n = self.session.sources.len();
        let h = (0..n).filter_map(|s| self.ready(s)).map(|(d, _)| d.height).max()? as f32;
        let sizes: Vec<Option<Vec2>> = (0..n)
            .map(|s| self.ready(s).map(|(d, _)| Vec2::new(d.width as f32 * h / d.height as f32, h)))
            .collect();
        let w = sizes.iter().flatten().map(|v| v.x).fold(0.0, f32::max);
        Some((Vec2::new(w, h), sizes))
    }

    // ---------- loading ----------

    fn update_wanted(&mut self) {
        let mut order: Vec<PathBuf> = Vec::new();
        let n = self.session.comparisons.len();
        let push_cmp = |order: &mut Vec<PathBuf>, i: usize, first: &[usize]| {
            if let Some(c) = self.session.comparisons.get(i) {
                for &s in first {
                    if let Some(Some(it)) = c.items.get(s) {
                        order.push(it.path.clone());
                    }
                }
                for it in c.items.iter().flatten() {
                    if !order.contains(&it.path) {
                        order.push(it.path.clone());
                    }
                }
            }
        };
        if n > 0 {
            push_cmp(&mut order, self.cur, &[self.a, self.b]);
            for d in [1isize, -1, 2] {
                let i = self.cur as isize + d;
                if i >= 0 && (i as usize) < n {
                    push_cmp(&mut order, i as usize, &[self.a, self.b]);
                }
            }
        }
        let (cache, pre) = (&self.cache, &self.predecode.paths);
        self.loader.want(&order, |p| cache.contains_key(p) || pre.contains(p));
        self.wanted = order.into_iter().collect();
        self.want_dirty = false;
        // Only the comparison on screen keeps its pixels in RAM; the rest are
        // drawn from their textures alone.
        let current = self.current_paths();
        for (p, e) in self.cache.iter_mut() {
            if let Entry::Ready { img, .. } = e
                && img.pixels.is_some()
                && !current.contains(p)
            {
                img.pixels = None;
            }
        }
        self.evict();
    }

    fn poll_loader(&mut self) {
        let mut results = self.loader.poll();
        for (p, r) in self.predecode.rx.try_iter() {
            self.predecode.paths.remove(&p);
            results.push((p, r));
        }
        if results.is_empty() {
            return;
        }
        let current = self.current_paths();
        for (p, r) in results {
            match r {
                LoadResult::Done(mut d) => {
                    let up = {
                        let renderer = self.render.renderer.read();
                        let gpu = renderer.callback_resources.get::<Gpu>().expect("gpu");
                        gpu.upload(&self.render.device, &self.render.queue, &d)
                    };
                    match up {
                        Ok(g) => {
                            d.gpu_bytes = None;
                            if !current.contains(&p) {
                                d.pixels = None;
                            }
                            self.cache.insert(p, Entry::Ready { img: d, gpu: g, last: self.tick });
                        }
                        Err(e) => {
                            self.cache.insert(p, Entry::Failed(e));
                        }
                    }
                }
                LoadResult::Failed(e) => {
                    self.cache.insert(p, Entry::Failed(e));
                }
                LoadResult::Skipped => {
                    if self.wanted.contains(&p) {
                        self.want_dirty = true;
                    }
                }
            }
        }
        self.evict();
    }

    /// Decode again, in the background, the images under the pointer whose
    /// pixels are not in memory, so the readout can show their values.
    fn request_pixels(&mut self, ctx: &egui::Context) {
        let Some(h) = &self.hover else { return };
        let sources = match self.prefs.mode {
            Mode::Slider | Mode::Diff => vec![self.a, self.b],
            _ => vec![h.source],
        };
        for s in sources {
            let Some(it) = self.item(s) else { continue };
            let p = it.path.clone();
            let missing = matches!(self.cache.get(&p), Some(Entry::Ready { img, .. }) if img.pixels.is_none());
            if !missing || self.pix_inflight.contains(&p) {
                continue;
            }
            self.pix_inflight.insert(p.clone());
            let (tx, ctx) = (self.pix_tx.clone(), ctx.clone());
            std::thread::spawn(move || {
                let r = std::panic::catch_unwind(|| loader::decode(&p)).unwrap_or_else(|_| Err("decoder crashed".into()));
                let _ = tx.send((p, r));
                ctx.request_repaint();
            });
        }
    }

    fn poll_pixels(&mut self) {
        let current = self.current_paths();
        for (p, r) in self.pix_rx.try_iter() {
            self.pix_inflight.remove(&p);
            let Ok(d) = r else { continue };
            if !current.contains(&p) {
                continue;
            }
            // The same image still: a file rewritten meanwhile was reloaded.
            if let Some(Entry::Ready { img, .. }) = self.cache.get_mut(&p)
                && img.pixels.is_none()
                && (img.width, img.height, img.file_size) == (d.width, d.height, d.file_size)
            {
                img.pixels = d.pixels;
            }
        }
    }

    /// Apply folder changes once they settle (writes come in bursts).
    fn poll_watch(&mut self, ctx: &egui::Context) {
        if let Some(w) = &self.watch {
            for p in w.rx.try_iter() {
                self.changed.insert(p);
                self.changed_at = Some(Instant::now());
            }
        }
        let Some(t) = self.changed_at else { return };
        let settle = Duration::from_millis(400);
        if t.elapsed() < settle {
            ctx.request_repaint_after(settle - t.elapsed());
            return;
        }
        self.changed_at = None;
        for p in std::mem::take(&mut self.changed) {
            self.cache.remove(&p);
        }
        let before = self.session.comparisons.len();
        let s = self.session.rescan();
        self.set_session(s, true);
        let after = self.session.comparisons.len();
        if after != before {
            self.toast(format!("Folder updated: {after} comparisons"));
        }
    }

    fn evict(&mut self) {
        let size = |e: &Entry| match e {
            Entry::Ready { img, gpu, .. } => img.cpu_bytes() + gpu.bytes,
            Entry::Failed(_) => 0,
        };
        let mut total: u64 = self.cache.values().map(size).sum();
        if total <= CACHE_BUDGET {
            return;
        }
        let mut victims: Vec<(u64, PathBuf, u64)> = self
            .cache
            .iter()
            .filter(|(p, _)| !self.wanted.contains(*p))
            .filter_map(|(p, e)| match e {
                Entry::Ready { last, .. } => Some((*last, p.clone(), size(e))),
                _ => None,
            })
            .collect();
        victims.sort_by_key(|v| v.0);
        for (_, p, bytes) in victims {
            if total <= CACHE_BUDGET {
                break;
            }
            self.cache.remove(&p);
            total -= bytes;
        }
    }

    fn touch_current(&mut self) {
        let tick = self.tick;
        if let Some(c) = self.session.comparisons.get(self.cur) {
            for it in c.items.iter().flatten() {
                if let Some(Entry::Ready { last, .. }) = self.cache.get_mut(&it.path) {
                    *last = tick;
                }
            }
        }
    }

    // ---------- view ----------

    fn zoom_at(&mut self, p: Vec2, factor: f32) {
        self.coast = None;
        let new = (self.view.zoom * factor).clamp(0.02, 256.0);
        let k = new / self.view.zoom;
        self.view.off = p - (p - self.view.off) * k;
        self.view.zoom = new;
        self.view.fit = Fit::Free;
    }

    fn zoom_center(&mut self, factor: f32) {
        let c = self.tile_size_px() * 0.5;
        self.zoom_at(c, factor);
    }

    fn zoom_100(&mut self) {
        let c = self.tile_size_px() * 0.5;
        let f = 1.0 / self.view.zoom;
        self.zoom_at(c, f);
        self.view.off = self.view.off.round();
    }

    fn start_coast(&mut self, now: f64, ppp: f32) {
        let hist: Vec<(f64, Pos2)> = self.drag_hist.drain(..).collect();
        let (Some(&(t1, p1)), Some(&(t0, p0))) = (hist.last(), hist.iter().find(|(t, _)| now - t <= 0.08)) else {
            return;
        };
        // Held still before letting go: no fling.
        if now - t1 > 0.05 || t1 - t0 < 0.005 {
            return;
        }
        let v = (p1 - p0) / (t1 - t0) as f32;
        let min_v = 5.0 * ppp;
        let mut amp = Vec2::new(
            if v.x.abs() > min_v { v.x * COAST_AMPLITUDE } else { 0.0 },
            if v.y.abs() > min_v { v.y * COAST_AMPLITUDE } else { 0.0 },
        );
        match self.view.fit {
            Fit::Width => amp.x = 0.0,
            Fit::Height => amp.y = 0.0,
            _ => {}
        }
        if amp != Vec2::ZERO {
            self.coast = Some(Coast { start: now, base: self.view.off, amp });
        }
    }

    fn step_coast(&mut self, ctx: &egui::Context, now: f64) {
        let Some(c) = &self.coast else { return };
        let e = (-(now - c.start) / COAST_TAU).exp() as f32;
        let rest = c.amp * e;
        self.view.off = c.base + c.amp - rest;
        if rest.x.abs() < 0.5 && rest.y.abs() < 0.5 {
            self.coast = None;
        } else {
            ctx.request_repaint();
        }
    }

    fn tile_size_px(&self) -> Vec2 {
        self.tiles_px.first().map(|r| r.size()).unwrap_or(self.view_rect_px.size())
    }

    fn set_fit(&mut self, f: Fit) {
        self.coast = None;
        self.view.fit = f;
        // Start a fit with the free axis at the top/left.
        match f {
            Fit::Width => self.view.off.y = 0.0,
            Fit::Height => self.view.off.x = 0.0,
            _ => {}
        }
    }

    /// A zoom the user picked, as opposed to a double-click's quick look: new
    /// comparisons start with it too.
    fn pick_zoom(&mut self, z: StartZoom) {
        self.prefs.start_zoom = z;
        match z {
            StartZoom::Auto => {}
            StartZoom::Actual => self.zoom_100(),
            StartZoom::Width => self.set_fit(Fit::Width),
            StartZoom::Height => self.set_fit(Fit::Height),
            StartZoom::Window => self.set_fit(Fit::Window),
        }
    }

    fn apply_fit(&mut self, vp: Vec2, canvas: Vec2) {
        if canvas.x <= 0.0 || canvas.y <= 0.0 || vp.x <= 0.0 || vp.y <= 0.0 {
            return;
        }
        // Window or tile resized: keep what is at the center of the view there.
        if self.last_vp != vp {
            if self.last_vp.x > 0.0 && self.view.fit == Fit::Free {
                self.view.off += ((vp - self.last_vp) * 0.5).round();
            }
            self.last_vp = vp;
        }
        if self.fresh_view && !self.comparison_loading() {
            self.fresh_view = false;
            let fits = canvas.x <= vp.x && canvas.y <= vp.y;
            match self.prefs.start_zoom {
                StartZoom::Width => self.set_fit(Fit::Width),
                StartZoom::Height => self.set_fit(Fit::Height),
                StartZoom::Auto if fits => self.start_at_100(vp, canvas),
                StartZoom::Actual => self.start_at_100(vp, canvas),
                StartZoom::Auto | StartZoom::Window => self.set_fit(Fit::Window),
            }
        }
        let axis = |off: f32, vp: f32, content: f32| {
            if content <= vp { (vp - content) * 0.5 } else { off.clamp(vp - content, 0.0) }
        };
        let v = &mut self.view;
        match v.fit {
            Fit::Width => {
                v.zoom = vp.x / canvas.x;
                v.off.x = 0.0;
                v.off.y = axis(v.off.y, vp.y, canvas.y * v.zoom);
            }
            Fit::Height => {
                v.zoom = vp.y / canvas.y;
                v.off.y = 0.0;
                v.off.x = axis(v.off.x, vp.x, canvas.x * v.zoom);
            }
            Fit::Window => {
                v.zoom = (vp.x / canvas.x).min(vp.y / canvas.y);
                v.off = (vp - canvas * v.zoom) * 0.5;
            }
            Fit::Free => {
                // Keep at least a sliver of the image on screen.
                let c = canvas * v.zoom;
                v.off.x = v.off.x.clamp(vp.x * 0.1 - c.x, vp.x * 0.9);
                v.off.y = v.off.y.clamp(vp.y * 0.1 - c.y, vp.y * 0.9);
            }
        }
    }

    fn start_at_100(&mut self, vp: Vec2, canvas: Vec2) {
        self.view.zoom = 1.0;
        self.view.fit = Fit::Free;
        self.view.off = ((vp - canvas) * 0.5).round();
    }

    fn grid_tiles(rect: Rect, n: usize, aspect: f32) -> Vec<Rect> {
        if n == 0 {
            return Vec::new();
        }
        let gap = 2.0;
        let mut best = (1usize, 0.0f32);
        for cols in 1..=n {
            let rows = n.div_ceil(cols);
            let tw = (rect.width() - gap * (cols - 1) as f32) / cols as f32;
            let th = (rect.height() - gap * (rows - 1) as f32) / rows as f32;
            let s = (tw / aspect).min(th);
            if s > best.1 {
                best = (cols, s);
            }
        }
        let cols = best.0;
        let rows = n.div_ceil(cols);
        let tw = (rect.width() - gap * (cols - 1) as f32) / cols as f32;
        let th = (rect.height() - gap * (rows - 1) as f32) / rows as f32;
        (0..n)
            .map(|i| {
                let (c, r) = ((i % cols) as f32, (i / cols) as f32);
                let min = Pos2::new(rect.min.x + c * (tw + gap), rect.min.y + r * (th + gap));
                Rect::from_min_max(min.round(), (min + Vec2::new(tw, th)).round())
            })
            .collect()
    }

    /// Build the shader draw for one tile (rect in target pixels).
    #[allow(clippy::too_many_arguments)]
    fn make_draw(
        &self,
        tile: Rect,
        sizes: &[Option<Vec2>],
        mode: u32,
        sa: usize,
        sb: Option<usize>,
        split_px: f32,
        capture_alpha: bool,
        ppp: f32,
    ) -> Draw {
        let origin = (tile.min.to_vec2() + self.view.off).round();
        let ra = self.ready(sa);
        let rb = sb.and_then(|s| self.ready(s));
        let size = |s: usize| sizes.get(s).copied().flatten().unwrap_or(Vec2::splat(1.0));
        let sz_a = size(sa);
        let sz_b = sb.map(size).unwrap_or(Vec2::splat(1.0));
        let mut flags = 0;
        if let Some((_, g)) = ra {
            flags |= gpu::FLAG_A | if g.gray { gpu::FLAG_A_GRAY } else { 0 };
        }
        if let Some((_, g)) = rb {
            flags |= gpu::FLAG_B | if g.gray { gpu::FLAG_B_GRAY } else { 0 };
        }
        if self.prefs.nearest {
            flags |= gpu::FLAG_NEAREST;
        }
        if capture_alpha {
            flags |= gpu::FLAG_KEEP_ALPHA;
        } else if self.prefs.checker {
            flags |= gpu::FLAG_CHECKER;
        }
        let tex = |r: Option<(&Decoded, &GpuImage)>| r.map(|(d, _)| [d.width as f32, d.height as f32]).unwrap_or([1.0, 1.0]);
        let (ta, tb) = (tex(ra), tex(rb));
        let divider = if mode == gpu::MODE_SLIDER && !capture_alpha { ppp.round().max(1.0) } else { 0.0 };
        Draw {
            rect: [tile.min.x, tile.min.y, tile.width(), tile.height()],
            params: Params {
                oss: [origin.x, origin.y, self.view.zoom, split_px.round()],
                sizes: [sz_a.x, sz_a.y, sz_b.x, sz_b.y],
                tex: [ta[0], ta[1], tb[0], tb[1]],
                misc: [self.prefs.diff_gain, divider, (8.0 * ppp).round(), BG_GRAY],
                mode: [mode, flags, 0, 0],
            },
            a: ra.map(|(_, g)| g.view.clone()),
            b: rb.map(|(_, g)| g.view.clone()),
        }
    }

    /// What the view shows right now: (mode, A, B) for a single tile.
    fn shown(&self) -> (u32, usize, Option<usize>) {
        match self.prefs.mode {
            Mode::Overlay | Mode::Grid => {
                let s = if self.space_held && self.session.sources.len() > 1 { self.b } else { self.a };
                (gpu::MODE_SINGLE, s, None)
            }
            Mode::Slider => (gpu::MODE_SLIDER, self.a, Some(self.b)),
            Mode::Diff => (gpu::MODE_DIFF, self.a, Some(self.b)),
        }
    }

    // ---------- actions ----------

    // ---------- updates ----------

    fn check_for_update(&mut self, ctx: &egui::Context, manual: bool) {
        self.update = UpdateState::Checking;
        let (tx, ctx) = (self.update_tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(UpdateMsg::Checked { result: update::check(), manual });
            ctx.request_repaint();
        });
    }

    fn apply_update(&mut self, ctx: &egui::Context) {
        let UpdateState::Available(u) = &self.update else { return };
        let u = u.clone();
        self.update = UpdateState::Downloading(u.clone());
        let (tx, ctx) = (self.update_tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(UpdateMsg::Applied(update::apply(&u)));
            ctx.request_repaint();
        });
    }

    fn poll_update(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.update_rx.try_recv() {
            match msg {
                UpdateMsg::Checked { result, manual } => {
                    self.update = UpdateState::Idle;
                    match result {
                        Ok(Some(u)) => {
                            self.update_hidden = false;
                            self.update = UpdateState::Available(u);
                        }
                        Ok(None) if manual => self.toast(format!("img-ab {} is the latest version", update::VERSION)),
                        Err(e) if manual => self.toast(format!("Couldn't check for updates: {e}")),
                        _ => {}
                    }
                }
                UpdateMsg::Applied(Ok(())) => {
                    // Reopen what is open now in the new version.
                    let paths = if self.session.is_folders() { self.session.folders.clone() } else { self.session.files.clone() };
                    *self.relaunch.lock().unwrap() = Some(paths);
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                UpdateMsg::Applied(Err(e)) => {
                    self.toast(format!("Update failed: {e}"));
                    // Offer it again.
                    if let UpdateState::Downloading(u) = std::mem::replace(&mut self.update, UpdateState::Idle) {
                        self.update = UpdateState::Available(u);
                    }
                }
            }
        }
    }

    fn update_banner(&mut self, ctx: &egui::Context) {
        let text = match &self.update {
            UpdateState::Available(u) if !self.update_hidden => format!("img-ab {} is available", u.version),
            UpdateState::Downloading(u) => format!("Downloading img-ab {}…", u.version),
            _ => return,
        };
        let downloading = matches!(self.update, UpdateState::Downloading(_));
        egui::Area::new(egui::Id::unique("update"))
            .anchor(Align2::RIGHT_TOP, [-12.0, 12.0])
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::new().fill(PANEL_BG).inner_margin(egui::Margin::symmetric(12, 8)).corner_radius(8.0).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(text).color(Color32::WHITE));
                        if downloading {
                            ui.spinner();
                        } else {
                            if ui.button("Update and restart").clicked() {
                                self.apply_update(ctx);
                            }
                            if ui.button("Later").on_hover_text("Right-click the view to update later").clicked() {
                                self.update_hidden = true;
                            }
                        }
                    });
                });
            });
    }

    fn toast(&mut self, msg: impl Into<String>) {
        self.toasts.push((msg.into(), Instant::now()));
    }

    fn file_name(p: &Path) -> String {
        p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
    }

    fn file_stem(p: &Path) -> String {
        p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
    }

    fn copy_all(&mut self, ctx: &egui::Context) {
        let paths: Vec<PathBuf> = self
            .session
            .comparisons
            .get(self.cur)
            .map(|c| c.items.iter().flatten().map(|i| i.path.clone()).collect())
            .unwrap_or_default();
        if paths.is_empty() {
            self.toast("Nothing to copy");
            return;
        }
        export::copy_images(paths, self.toast_tx.clone(), ctx.clone());
    }

    fn copy_current(&mut self, ctx: &egui::Context) {
        match self.item(self.a).map(|i| i.path.clone()) {
            Some(p) => export::copy_images(vec![p], self.toast_tx.clone(), ctx.clone()),
            None => self.toast("Image A is missing in this comparison"),
        }
    }

    fn copy_clipboard(&mut self, ctx: &egui::Context) {
        let (Some((d, _)), Some(it)) = (self.ready(self.a), self.item(self.a)) else {
            self.toast("Image A is not loaded");
            return;
        };
        if let Some(px) = d.to_rgba8() {
            export::copy_to_clipboard(d.width, d.height, px, self.toast_tx.clone(), ctx.clone());
            return;
        }
        // Its pixels aren't in memory: read the file again.
        let (p, toast, ctx) = (it.path.clone(), self.toast_tx.clone(), ctx.clone());
        std::thread::spawn(move || match loader::decode(&p) {
            Ok(d) => {
                let px = d.to_rgba8().unwrap_or_default();
                export::copy_to_clipboard(d.width, d.height, px, toast, ctx);
            }
            Err(e) => {
                let _ = toast.send(format!("Clipboard failed: {e}"));
                ctx.request_repaint();
            }
        });
    }

    fn capture(&mut self, ctx: &egui::Context, native: bool) {
        let Some((canvas, sizes)) = self.canvas() else {
            self.toast("Nothing to capture yet");
            return;
        };
        let ppp = ctx.pixels_per_point();
        let n = self.session.sources.len();
        let mut targets: Vec<(String, u32, u32, Vec<Draw>)> = Vec::new();
        let name_of = |s: usize, app: &App| app.item(s).map(|i| Self::file_stem(&i.path)).unwrap_or_else(|| "missing".into());
        if native {
            let (w, h) = (canvas.x.round() as u32, canvas.y.round() as u32);
            let saved = (self.view.zoom, self.view.off);
            self.view.zoom = 1.0;
            self.view.off = Vec2::ZERO;
            let tile = Rect::from_min_size(Pos2::ZERO, Vec2::new(w as f32, h as f32));
            for s in 0..n {
                if self.ready(s).is_some() {
                    let d = self.make_draw(tile, &sizes, gpu::MODE_SINGLE, s, None, 0.0, true, ppp);
                    targets.push((format!("{}_{}.png", s + 1, name_of(s, self)), w, h, vec![d]));
                }
            }
            (self.view.zoom, self.view.off) = saved;
        } else {
            let vr = self.view_rect_px;
            let full = Rect::from_min_size(Pos2::ZERO, vr.size());
            let (w, h) = (full.width().round() as u32, full.height().round() as u32);
            let split = (self.split * full.width()).round();
            match self.prefs.mode {
                Mode::Overlay => {
                    for s in 0..n {
                        if self.ready(s).is_some() {
                            let d = self.make_draw(full, &sizes, gpu::MODE_SINGLE, s, None, 0.0, false, ppp);
                            targets.push((format!("{}_{}.png", s + 1, name_of(s, self)), w, h, vec![d]));
                        }
                    }
                }
                Mode::Slider => {
                    let d = self.make_draw(full, &sizes, gpu::MODE_SLIDER, self.a, Some(self.b), split, false, ppp);
                    let name = format!("{}_{}_{}_{}.png", self.a + 1, name_of(self.a, self), self.b + 1, name_of(self.b, self));
                    targets.push((name, w, h, vec![d]));
                }
                Mode::Diff => {
                    let d = self.make_draw(full, &sizes, gpu::MODE_DIFF, self.a, Some(self.b), 0.0, false, ppp);
                    targets.push((format!("diff_{}_{}.png", self.a + 1, self.b + 1), w, h, vec![d]));
                }
                Mode::Grid => {
                    let draws = self
                        .tiles_px
                        .iter()
                        .enumerate()
                        .map(|(s, t)| {
                            let t = t.translate(-vr.min.to_vec2());
                            self.make_draw(t, &sizes, gpu::MODE_SINGLE, s, None, 0.0, false, ppp)
                        })
                        .collect();
                    targets.push(("grid.png".into(), w, h, draws));
                }
            }
        }
        if targets.is_empty() {
            self.toast("Nothing to capture yet");
            return;
        }
        let dir = export::captures_dir().join(format!(
            "{}-{}",
            if native { "export" } else { "capture" },
            export::timestamp()
        ));
        let mut jobs = Vec::new();
        {
            let mut renderer = self.render.renderer.write();
            let gpu = renderer.callback_resources.get_mut::<Gpu>().expect("gpu");
            for (name, w, h, draws) in targets {
                match gpu.render_offscreen(&self.render.device, &self.render.queue, w, h, &draws) {
                    Ok(rgba) => jobs.push(export::PngJob { path: dir.join(name), width: w, height: h, rgba }),
                    Err(e) => {
                        drop(renderer);
                        self.toast(format!("Capture failed: {e}"));
                        return;
                    }
                }
            }
        }
        self.toast(format!("Saving {} capture{}…", jobs.len(), if jobs.len() == 1 { "" } else { "s" }));
        export::save_pngs(jobs, dir, self.toast_tx.clone(), ctx.clone());
    }

    fn open_dialog(&mut self, folders: bool) {
        let picked = if folders {
            rfd::FileDialog::new().set_title("Open folders to compare").pick_folders()
        } else {
            rfd::FileDialog::new()
                .set_title("Open images to compare")
                .add_filter("Images", scan::IMAGE_EXTS)
                .pick_files()
        };
        if let Some(p) = picked {
            self.add_paths(p);
        }
    }

    fn toggle_fullscreen(&mut self, ctx: &egui::Context) {
        let fs = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
        self.prefs.fullscreen = !fs;
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(!fs));
    }

    fn rescan(&mut self) {
        let s = self.session.rescan();
        self.cache.clear();
        self.set_session(s, true);
        self.toast("Re-read from disk");
    }

    fn remove_source(&mut self, s: usize) {
        if s < self.session.sources.len() {
            let name = self.session.sources[s].name.clone();
            let ns = self.session.without_source(s);
            self.set_session(ns, true);
            self.toast(format!("Removed {name}"));
        }
    }

    fn toggle_mode(&mut self, m: Mode) {
        self.prefs.mode = if self.prefs.mode == m { Mode::Overlay } else { m };
        if self.prefs.mode == Mode::Grid || self.prefs.mode == Mode::Overlay {
            // tile size changes: refit if we were fitting
        }
    }

    // ---------- input ----------

    fn handle_keys(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() {
            self.space_held = false;
            return;
        }
        self.space_held = ctx.input(|i| i.key_down(Key::Space));
        let events = ctx.input(|i| i.events.clone());
        for ev in events {
            let egui::Event::Key { key, pressed: true, modifiers: m, .. } = ev else { continue };
            let digit = match key {
                Key::Num1 => Some(0),
                Key::Num2 => Some(1),
                Key::Num3 => Some(2),
                Key::Num4 => Some(3),
                Key::Num5 => Some(4),
                Key::Num6 => Some(5),
                Key::Num7 => Some(6),
                Key::Num8 => Some(7),
                Key::Num9 => Some(8),
                _ => None,
            };
            if let Some(d) = digit {
                if m.command {
                    self.select_b(d);
                } else {
                    self.select_a(d);
                }
                continue;
            }
            let ns = self.session.sources.len();
            match key {
                Key::ArrowLeft if m.shift => self.select_b(self.b.saturating_sub(1)),
                Key::ArrowRight if m.shift => self.select_b((self.b + 1).min(ns.saturating_sub(1))),
                Key::ArrowLeft => self.select_a(self.a.saturating_sub(1)),
                Key::ArrowRight => self.select_a((self.a + 1).min(ns.saturating_sub(1))),
                Key::ArrowUp | Key::PageUp => self.go(self.cur as isize - 1),
                Key::ArrowDown | Key::PageDown => self.go(self.cur as isize + 1),
                Key::Home => self.go(0),
                Key::End => self.go(self.session.comparisons.len() as isize - 1),
                Key::O if m.command => self.open_dialog(m.shift),
                Key::C if m.command => self.copy_clipboard(ctx),
                Key::H => self.show_help = !self.show_help,
                Key::I => self.prefs.show_info = !self.prefs.show_info,
                Key::L => {
                    self.prefs.show_list = !self.prefs.show_list;
                    self.list_scroll_to = true;
                }
                Key::M => self.cycle_grouping(),
                Key::A => self.prefs.mode = if self.prefs.mode == Mode::Slider { Mode::Overlay } else { Mode::Slider },
                Key::X => self.toggle_mode(Mode::Diff),
                Key::G => self.toggle_mode(Mode::Grid),
                Key::Q => self.pick_zoom(StartZoom::Actual),
                Key::W => self.zoom_center(2.0 / 3.0),
                Key::E => self.zoom_center(1.5),
                Key::R => self.pick_zoom(StartZoom::Width),
                Key::T => self.pick_zoom(StartZoom::Height),
                Key::Z => self.pick_zoom(StartZoom::Window),
                Key::Y => self.prefs.nearest = !self.prefs.nearest,
                Key::K => self.prefs.checker = !self.prefs.checker,
                Key::OpenBracket => self.prefs.diff_gain = (self.prefs.diff_gain / 2.0).max(1.0),
                Key::CloseBracket => self.prefs.diff_gain = (self.prefs.diff_gain * 2.0).min(256.0),
                Key::S => self.capture(ctx, m.shift),
                Key::D if m.shift => self.copy_current(ctx),
                Key::D => self.copy_all(ctx),
                Key::F | Key::F11 => self.toggle_fullscreen(ctx),
                Key::F5 => self.rescan(),
                Key::Delete => self.remove_source(self.a),
                Key::C => self.clear(),
                Key::Escape => {
                    if egui::Popup::is_any_open(ctx) {
                        // egui closes the menu itself; do not exit.
                    } else if self.show_help {
                        self.show_help = false;
                    } else {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                }
                _ => {}
            }
        }
    }

    // ---------- drawing ----------

    fn view_ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let rect = ui.max_rect();
        let ppp = ctx.pixels_per_point();
        let resp = ui.allocate_rect(rect, Sense::click_and_drag());
        let rect_px = Rect::from_min_max((rect.min.to_vec2() * ppp).to_pos2(), (rect.max.to_vec2() * ppp).to_pos2());
        self.view_rect_px = rect_px;

        if self.session.is_empty() {
            self.welcome(ui, rect);
            resp.context_menu(|ui| self.context_menu(ui));
            return;
        }

        let canvas = self.canvas();
        let aspect = canvas.as_ref().map(|(c, _)| c.x / c.y).unwrap_or(16.0 / 9.0);
        self.tiles_px = if self.prefs.mode == Mode::Grid {
            Self::grid_tiles(rect_px, self.session.sources.len(), aspect)
        } else {
            vec![rect_px]
        };
        if let Some((c, _)) = &canvas {
            let vp = self.tile_size_px();
            self.apply_fit(vp, *c);
        }

        // Pointer interaction.
        let pointer = ctx.input(|i| i.pointer.hover_pos()).map(|p| (p.to_vec2() * ppp).to_pos2());
        let tile_under = pointer.and_then(|p| self.tiles_px.iter().position(|t| t.contains(p)));
        let now = ctx.input(|i| i.time);
        // Any press on the view catches a glide at once, before a drag even starts.
        if resp.is_pointer_button_down_on() || (ctx.input(|i| i.pointer.any_pressed()) && resp.hovered()) {
            self.coast = None;
        }
        if resp.drag_started() {
            self.coast = None;
            self.drag_hist.clear();
        }
        if resp.dragged() {
            if let Some(p) = pointer {
                self.drag_hist.push_back((now, p));
                while self.drag_hist.front().is_some_and(|(t, _)| now - t > 0.1) {
                    self.drag_hist.pop_front();
                }
            }
            let d = resp.drag_delta() * ppp;
            match self.view.fit {
                Fit::Width => self.view.off.y += d.y,
                Fit::Height => self.view.off.x += d.x,
                _ => {
                    self.view.off += d;
                    self.view.fit = Fit::Free;
                }
            }
        }
        if resp.drag_stopped() {
            self.start_coast(now, ppp);
        }
        self.step_coast(&ctx, now);
        if resp.hovered()
            && let (Some(p), Some(t)) = (pointer, tile_under)
        {
            let local = p - self.tiles_px[t].min;
            let (scroll, zd) = ctx.input(|i| (i.smooth_scroll_delta.y, i.zoom_delta()));
            let factor = zd * (scroll * 0.0045).exp();
            if (factor - 1.0).abs() > 1e-4 {
                self.zoom_at(local, factor);
            }
            if resp.double_clicked() {
                if self.view.fit == Fit::Free && (self.view.zoom - 1.0).abs() < 1e-3 {
                    self.set_fit(Fit::Window);
                } else {
                    let f = 1.0 / self.view.zoom;
                    self.zoom_at(local, f);
                    self.view.off = self.view.off.round();
                }
            }
            if self.prefs.mode == Mode::Slider && !ctx.input(|i| i.modifiers.shift) {
                self.split = ((p.x - rect_px.min.x) / rect_px.width()).clamp(0.0, 1.0);
            }
            if self.prefs.mode == Mode::Grid && resp.clicked() {
                self.select_a(t);
            }
        }
        if let Some((c, _)) = &canvas {
            self.apply_fit(self.tile_size_px(), *c);
        }

        // Hover readout.
        self.hover = None;
        if let (Some(p), Some(t)) = (pointer, tile_under) {
            let local = p - self.tiles_px[t].min;
            let cpos = (local - self.view.off.round()) / self.view.zoom;
            let (mode, sa, sb) = self.shown();
            let source = match self.prefs.mode {
                Mode::Grid => t,
                Mode::Slider if p.x >= rect_px.min.x + self.split * rect_px.width() => sb.unwrap_or(sa),
                _ => {
                    let _ = mode;
                    sa
                }
            };
            self.hover = Some(Hover { canvas: cpos, source });
        }

        // Paint.
        let sizes = canvas.as_ref().map(|(_, s)| s.clone()).unwrap_or_default();
        let painter = ui.painter_at(rect);
        let tiles = self.tiles_px.clone();
        for (t, tile) in tiles.iter().enumerate() {
            let (mode, sa, sb) = if self.prefs.mode == Mode::Grid { (gpu::MODE_SINGLE, t, None) } else { self.shown() };
            let split = rect_px.min.x + self.split * rect_px.width();
            let draw = self.make_draw(*tile, &sizes, mode, sa, sb, split, false, ppp);
            let tile_pts = Rect::from_min_max((tile.min.to_vec2() / ppp).to_pos2(), (tile.max.to_vec2() / ppp).to_pos2());
            painter.add(egui_wgpu::Callback::new_paint_callback(tile_pts, ViewCallback::new(draw)));

            // Status of images that cannot be drawn; in slider mode each in its own half.
            let mut notes = Vec::new();
            let mut halves: Vec<(Pos2, String)> = Vec::new();
            for (k, s) in std::iter::once(sa).chain(sb).enumerate() {
                let before = notes.len();
                let name = self.session.sources.get(s).map(|x| x.name.as_str()).unwrap_or("?");
                match self.slot(s) {
                    Slot::Missing => notes.push(format!("{} {name}: no image in this comparison", s + 1)),
                    Slot::Failed(e) => notes.push(format!("{} {name}: {e}", s + 1)),
                    Slot::Loading => notes.push(format!("{} {name}: loading…", s + 1)),
                    Slot::Ready(..) => {}
                }
                if self.prefs.mode == Mode::Slider && notes.len() > before {
                    let x = if k == 0 { tile_pts.left() + tile_pts.width() * 0.25 } else { tile_pts.left() + tile_pts.width() * 0.75 };
                    halves.push((Pos2::new(x, tile_pts.center().y), notes.pop().unwrap()));
                }
            }
            for (pos, text) in halves {
                painter.text(pos, Align2::CENTER_CENTER, text, egui::FontId::proportional(18.0), Color32::from_gray(170));
            }
            if !notes.is_empty() {
                painter.text(
                    tile_pts.center(),
                    Align2::CENTER_CENTER,
                    notes.join("\n"),
                    egui::FontId::proportional(18.0),
                    Color32::from_gray(170),
                );
            }
            if self.prefs.mode == Mode::Grid {
                let name = self.session.sources.get(t).map(|x| x.name.as_str()).unwrap_or("");
                let col = if t == self.a { COLOR_A } else { Color32::WHITE };
                let galley = painter.layout_no_wrap(format!("{}  {name}", t + 1), egui::FontId::proportional(15.0), col);
                let r = Rect::from_min_size(tile_pts.min + Vec2::new(6.0, 6.0), galley.size()).expand(4.0);
                painter.rect_filled(r, 4.0, PANEL_BG);
                painter.galley(r.min + Vec2::splat(4.0), galley, col);
                if t == self.a {
                    painter.rect_stroke(tile_pts.shrink(1.0), 0.0, egui::Stroke::new(2.0, COLOR_A), egui::StrokeKind::Inside);
                }
            }
        }
        if self.prefs.mode == Mode::Slider && self.view_has_content() {
            // Handle on the divider so the split is easy to find.
            let x = (rect_px.min.x + self.split * rect_px.width()).round() / ppp;
            let y = rect.center().y;
            painter.circle_filled(Pos2::new(x, y), 9.0, Color32::from_black_alpha(160));
            painter.circle_stroke(Pos2::new(x, y), 9.0, egui::Stroke::new(1.5, Color32::WHITE));
        }

        resp.context_menu(|ui| self.context_menu(ui));
    }

    fn view_has_content(&self) -> bool {
        self.canvas().is_some()
    }

    fn welcome(&mut self, ui: &mut egui::Ui, rect: Rect) {
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink(32.0)).layout(egui::Layout::top_down(egui::Align::Center)));
        let ui = &mut child;
        ui.add_space((rect.height() * 0.12).max(10.0));
        ui.label(RichText::new("img-ab").size(110.0).color(Color32::from_gray(70)).strong());
        ui.label(RichText::new("Drag and drop images or folders anywhere in this window").size(20.0));
        ui.add_space(14.0);
        ui.horizontal(|ui| {
            let w = 380.0;
            ui.add_space(((ui.available_width() - w) * 0.5).max(0.0));
            if ui.add(egui::Button::new(RichText::new("Open images…  (Ctrl+O)").size(16.0))).clicked() {
                self.open_dialog(false);
            }
            if ui.add(egui::Button::new(RichText::new("Open folders…  (Ctrl+Shift+O)").size(16.0))).clicked() {
                self.open_dialog(true);
            }
        });
        ui.add_space(10.0);
        ui.label(
            RichText::new(
                "Several images: compare them directly.   Several folders: files are matched by name (or position).   \
                 One folder of slow.pics images: grouped by frame.",
            )
            .color(Color32::from_gray(150)),
        );
        ui.add_space(24.0);
        egui::ScrollArea::vertical().max_height(ui.available_height()).show(ui, |ui| {
            if !self.recent.is_empty() {
                ui.label(RichText::new("Recent").size(16.0).strong());
                ui.add_space(4.0);
                ui.scope(|ui| {
                    ui.set_max_width(ui.available_width().min(760.0));
                    self.recent_buttons(ui);
                });
                ui.add_space(24.0);
            }
            egui::Grid::new("welcome_keys").num_columns(2).spacing([24.0, 6.0]).show(ui, |ui| {
                for (k, d) in SHORTCUTS {
                    ui.label(RichText::new(*k).monospace().color(Color32::from_gray(210)));
                    ui.label(RichText::new(*d).color(Color32::from_gray(150)));
                    ui.end_row();
                }
            });
        });
    }

    fn context_menu(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        ui.set_min_width(300.0);
        let mut close = false;
        close |= ui.checkbox(&mut self.prefs.show_info, "Show info and navigator   (I)").clicked();
        close |= ui.checkbox(&mut self.show_help, "Show help   (H)").clicked();
        close |= ui.checkbox(&mut self.prefs.show_list, "Show comparison list   (L)").clicked();
        ui.separator();
        if ui.button("Zoom out   (W)").clicked() {
            self.zoom_center(2.0 / 3.0);
            close = true;
        }
        if ui.button("Zoom in   (E)").clicked() {
            self.zoom_center(1.5);
            close = true;
        }
        if ui.radio(self.view.fit == Fit::Free && (self.view.zoom - 1.0).abs() < 1e-3, "100% zoom   (Q)").clicked() {
            self.pick_zoom(StartZoom::Actual);
            close = true;
        }
        if ui.radio(self.view.fit == Fit::Width, "Fit to width   (R)").clicked() {
            self.pick_zoom(StartZoom::Width);
            close = true;
        }
        if ui.radio(self.view.fit == Fit::Height, "Fit to height   (T)").clicked() {
            self.pick_zoom(StartZoom::Height);
            close = true;
        }
        if ui.radio(self.view.fit == Fit::Window, "Fit to window   (Z)").clicked() {
            self.pick_zoom(StartZoom::Window);
            close = true;
        }
        let mut fs = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
        if ui.checkbox(&mut fs, "Fullscreen   (F)").clicked() {
            self.toggle_fullscreen(&ctx);
            close = true;
        }
        let mut smooth = !self.prefs.nearest;
        if ui.checkbox(&mut smooth, "Smooth sampling   (Y)").clicked() {
            self.prefs.nearest = !smooth;
            close = true;
        }
        close |= ui.checkbox(&mut self.prefs.checker, "Checkerboard behind transparency   (K)").clicked();
        ui.separator();
        for (m, k) in [(Mode::Overlay, "A"), (Mode::Slider, "A"), (Mode::Diff, "X"), (Mode::Grid, "G")] {
            if ui.radio(self.prefs.mode == m, format!("View mode: {}   ({k})", m.label())).clicked() {
                self.prefs.mode = m;
                close = true;
            }
        }
        if self.session.available.len() > 1 {
            ui.separator();
            for g in self.session.available.clone() {
                if ui.radio(self.session.grouping == g, format!("Match: {}   (M)", g.label())).on_hover_text(g.explain()).clicked() {
                    self.set_grouping(g);
                    close = true;
                }
            }
        }
        ui.separator();
        if ui.button("Capture view of all images   (S)").clicked() {
            self.capture(&ctx, false);
            close = true;
        }
        if ui.button("Export all images at canvas size   (Shift+S)").clicked() {
            self.capture(&ctx, true);
            close = true;
        }
        if ui.button("Copy image A   (Shift+D)").clicked() {
            self.copy_current(&ctx);
            close = true;
        }
        if ui.button("Copy all images   (D)").clicked() {
            self.copy_all(&ctx);
            close = true;
        }
        if ui.button("Copy image A to clipboard   (Ctrl+C)").clicked() {
            self.copy_clipboard(&ctx);
            close = true;
        }
        if ui.button("Open captures folder").clicked() {
            let d = export::captures_dir();
            let _ = std::fs::create_dir_all(&d);
            export::reveal(&d);
            close = true;
        }
        if ui.button("Open copies folder").clicked() {
            let d = export::copies_dir();
            let _ = std::fs::create_dir_all(&d);
            export::reveal(&d);
            close = true;
        }
        if !self.session.sources.is_empty() {
            ui.separator();
            for s in 0..self.session.sources.len() {
                let name = &self.session.sources[s].name;
                let (label, full) = match self.item(s) {
                    Some(it) => (format!("{}: {name}  —  {}", s + 1, Self::file_name(&it.path)), it.path.display().to_string()),
                    None => (format!("{}: {name}  (missing)", s + 1), String::new()),
                };
                let txt = if s == self.a {
                    RichText::new(label).color(COLOR_A)
                } else if s == self.b && self.prefs.mode != Mode::Overlay {
                    RichText::new(label).color(COLOR_B)
                } else {
                    RichText::new(label)
                };
                let r = ui.radio(s == self.a, txt);
                let r = if full.is_empty() { r } else { r.on_hover_text(full) };
                if r.clicked() {
                    self.select_a(s);
                    close = true;
                }
            }
        }
        ui.separator();
        if ui.button("Open images…   (Ctrl+O)").clicked() {
            ui.close();
            self.open_dialog(false);
        }
        if ui.button("Open folders…   (Ctrl+Shift+O)").clicked() {
            ui.close();
            self.open_dialog(true);
        }
        if self.recent.len() > self.first_closed_recent() {
            ui.menu_button("Open recent", |ui| {
                ui.set_width(560.0);
                if self.recent_buttons(ui) {
                    ui.close();
                }
                ui.separator();
                if ui.button("Clear this list").clicked() {
                    let open = self.first_closed_recent();
                    self.recent.truncate(open);
                    ui.close();
                }
            });
        }
        if ui.button("Re-read from disk   (F5)").clicked() {
            self.rescan();
            close = true;
        }
        if ui.button("Remove source A   (Delete)").clicked() {
            self.remove_source(self.a);
            close = true;
        }
        if ui.button("Clear comparison   (C)").clicked() {
            self.clear();
            close = true;
        }
        ui.separator();
        match &self.update {
            UpdateState::Available(u) => {
                if ui.button(format!("Update to img-ab {}", u.version)).clicked() {
                    self.apply_update(&ctx);
                    close = true;
                }
            }
            UpdateState::Downloading(u) => {
                ui.add_enabled(false, egui::Button::new(format!("Downloading img-ab {}…", u.version)));
            }
            UpdateState::Checking => {
                ui.add_enabled(false, egui::Button::new("Checking for updates…"));
            }
            UpdateState::Idle => {
                if ui.button(format!("Check for updates   (img-ab {})", update::VERSION)).clicked() {
                    self.check_for_update(&ctx, true);
                    close = true;
                }
            }
        }
        close |= ui.checkbox(&mut self.prefs.check_updates, "Check for updates at startup").clicked();
        if ui.button("Exit   (Esc)").clicked() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if close {
            ui.close();
        }
    }

    fn source_card(&self, ui: &mut egui::Ui, s: usize, role: &str, color: Color32, scale_to: Option<f32>) {
        let Some(src) = self.session.sources.get(s) else { return };
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!(" {role} ")).background_color(color).color(Color32::BLACK).strong().size(16.0));
            ui.label(RichText::new(format!("{}  {}", s + 1, src.name)).size(20.0).strong().color(Color32::WHITE));
        });
        let mut parts: Vec<String> = Vec::new();
        match self.item(s) {
            Some(it) => {
                parts.push(Self::file_name(&it.path));
                if self.session.grouping != Grouping::Files {
                    parts.push(format!("{} of {} in this source", it.pos + 1, src.count));
                }
                if let Some(n) = &it.note {
                    parts.push(format!("frame type {n}"));
                }
            }
            None => parts.push("no image in this comparison".into()),
        }
        match self.slot(s) {
            Slot::Ready(d, _) => {
                parts.push(format!("{}×{}", d.width, d.height));
                parts.push(d.color.to_string());
                parts.push(human_bytes(d.file_size));
                parts.push(format!("decoded in {:.0} ms", d.decode_ms));
                if let Some(h) = scale_to {
                    let k = h / d.height as f32;
                    if (k - 1.0).abs() > 1e-3 {
                        parts.push(format!("scaled ×{k:.2} to match"));
                    }
                }
            }
            Slot::Loading => parts.push("loading…".into()),
            Slot::Failed(e) => parts.push(format!("failed: {e}")),
            Slot::Missing => {}
        }
        ui.add(egui::Label::new(RichText::new(parts.join("   ·   ")).color(Color32::from_gray(200))).wrap_mode(egui::TextWrapMode::Extend));
    }

    fn info_overlay(&mut self, ctx: &egui::Context) {
        if self.session.is_empty() || !self.prefs.show_info {
            return;
        }
        let canvas_h = self.canvas().map(|(c, _)| c.y);
        let left = if self.prefs.show_list { LIST_W + 12.0 } else { 8.0 };
        let frame = egui::Frame::new().fill(PANEL_BG).inner_margin(egui::Margin::symmetric(10, 6)).corner_radius(6.0);
        let (_, sa, sb) = self.shown();
        let role_a = if sa == self.a { "A" } else { "B" };
        let col_a = if sa == self.a { COLOR_A } else { COLOR_B };
        if self.prefs.mode != Mode::Grid {
            egui::Area::new(egui::Id::unique("card_a"))
                .anchor(Align2::LEFT_TOP, [left, 8.0])
                .order(egui::Order::Foreground)
                .interactable(false)
                .show(ctx, |ui| {
                    frame.show(ui, |ui| {
                        if self.prefs.mode == Mode::Diff {
                            ui.label(RichText::new(format!("Difference |A − B|  ×{}   ( [ ] to change )", self.prefs.diff_gain)).strong());
                        }
                        self.source_card(ui, sa, role_a, col_a, canvas_h);
                    });
                });
        }
        if let Some(sb) = sb {
            egui::Area::new(egui::Id::unique("card_b"))
                .anchor(Align2::RIGHT_TOP, [-8.0, 8.0])
                .order(egui::Order::Foreground)
                .interactable(false)
                .show(ctx, |ui| {
                    frame.show(ui, |ui| {
                        self.source_card(ui, sb, "B", COLOR_B, canvas_h);
                    });
                });
        }
    }

    fn navigator(&mut self, ctx: &egui::Context) {
        if self.session.is_empty() || !self.prefs.show_info {
            self.nav_h = 0.0;
            return;
        }
        let screen = ctx.content_rect();
        let resp = egui::Area::new(egui::Id::unique("navigator"))
            .anchor(Align2::LEFT_BOTTOM, [0.0, 0.0])
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::new().fill(PANEL_BG).inner_margin(egui::Margin::symmetric(12, 8)).show(ui, |ui| {
                    ui.set_width(screen.width() - 24.0);
                    self.navigator_rows(ui);
                });
            });
        self.nav_h = resp.response.rect.height();
    }

    fn navigator_rows(&mut self, ui: &mut egui::Ui) {
        let n = self.session.comparisons.len();
        // Row 1: where am I.
        ui.horizontal(|ui| {
            if n > 1 {
                if ui.add_enabled(self.cur > 0, egui::Button::new("<")).on_hover_text("Previous comparison (Up)").clicked() {
                    self.go(self.cur as isize - 1);
                }
                if ui.add_enabled(self.cur + 1 < n, egui::Button::new(">")).on_hover_text("Next comparison (Down)").clicked() {
                    self.go(self.cur as isize + 1);
                }
            }
            ui.label(RichText::new(format!("Comparison {} / {}", (self.cur + 1).min(n), n)).strong().size(16.0));
            if let Some(c) = self.session.comparisons.get(self.cur)
                && !c.key.is_empty()
            {
                ui.label(RichText::new(&c.key).monospace().color(Color32::WHITE));
            }
            if let Some(warn) = self.name_mismatch() {
                ui.label(RichText::new("Warning: file names differ").color(Color32::from_rgb(240, 200, 80))).on_hover_text(warn);
            }
            ui.separator();
            let g = self.session.grouping;
            if self.session.available.len() > 1 {
                ui.label("Match:");
                let mut sel = g;
                egui::ComboBox::from_id_salt("grouping").selected_text(g.label()).show_ui(ui, |ui| {
                    for a in self.session.available.clone() {
                        ui.selectable_value(&mut sel, a, a.label()).on_hover_text(a.explain());
                    }
                });
                if sel != g {
                    self.set_grouping(sel);
                }
            } else {
                ui.label(RichText::new(g.label()).color(Color32::from_gray(170))).on_hover_text(g.explain());
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let fit = match self.view.fit {
                    Fit::Free => String::new(),
                    Fit::Width => " (fit width)".into(),
                    Fit::Height => " (fit height)".into(),
                    Fit::Window => " (fit window)".into(),
                };
                ui.label(format!(
                    "{}   ·   {:.0}%{}   ·   {}",
                    self.prefs.mode.label(),
                    self.view.zoom * 100.0,
                    fit,
                    if self.prefs.nearest { "nearest" } else { "smooth" }
                ));
                if self.loader.busy() > 0 {
                    ui.add(egui::Spinner::new());
                    ui.label(format!("decoding {}", self.loader.busy()));
                }
                if let Some(r) = self.readout() {
                    ui.label(RichText::new(r).monospace().color(Color32::from_gray(200)));
                }
            });
        });
        // Row 2: scrubber.
        if n > 1 {
            let mut idx = self.cur + 1;
            ui.spacing_mut().slider_width = ui.available_width() - 16.0;
            let r = ui.add(egui::Slider::new(&mut idx, 1..=n).show_value(false).trailing_fill(true));
            if r.changed() {
                self.go(idx as isize - 1);
            }
        }
        // Row 3: sources.
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            for s in 0..self.session.sources.len() {
                self.source_chip(ui, s);
            }
        });
    }

    fn source_chip(&mut self, ui: &mut egui::Ui, s: usize) {
        let src = self.session.sources[s].clone();
        let item = self.item(s).cloned();
        let is_a = s == self.a;
        let is_b = s == self.b && matches!(self.prefs.mode, Mode::Slider | Mode::Diff);
        let mut job = egui::text::LayoutJob::default();
        let base = egui::TextFormat { color: Color32::from_gray(230), ..Default::default() };
        let weak = egui::TextFormat { color: Color32::from_gray(150), ..Default::default() };
        let role = if is_a { "A " } else if is_b { "B " } else { "" };
        job.append(&format!("{role}{}  {}", s + 1, src.name), 0.0, if item.is_some() { base.clone() } else { weak.clone() });
        let pos = match (&item, self.session.grouping) {
            (None, _) => "  missing".to_string(),
            (Some(_), Grouping::Files) => String::new(),
            (Some(it), _) => format!("  {}/{}", it.pos + 1, src.count),
        };
        job.append(&pos, 0.0, weak);
        let fill = if is_a {
            COLOR_A.gamma_multiply(0.45)
        } else if is_b {
            COLOR_B.gamma_multiply(0.45)
        } else {
            Color32::from_gray(40)
        };
        let stroke = if is_a {
            egui::Stroke::new(1.5, COLOR_A)
        } else if is_b {
            egui::Stroke::new(1.5, COLOR_B)
        } else {
            egui::Stroke::new(1.0, Color32::from_gray(70))
        };
        let r = ui.add(egui::Button::new(job).fill(fill).stroke(stroke));
        let tip = match &item {
            Some(it) => format!(
                "{}\n{} of {} in {}\nClick: show as A   Ctrl+click: set as B",
                it.path.display(),
                it.pos + 1,
                src.count,
                src.location.as_ref().map(|p| p.display().to_string()).unwrap_or_default()
            ),
            None => format!(
                "{} has no image for this comparison.\n{}",
                src.location.as_ref().map(|p| p.display().to_string()).unwrap_or_default(),
                "Click: show as A   Ctrl+click: set as B"
            ),
        };
        let r = r.on_hover_text(tip);
        if r.clicked() {
            if ui.input(|i| i.modifiers.command) {
                self.select_b(s);
            } else {
                self.select_a(s);
            }
        }
        r.context_menu(|ui| {
            if ui.button("Show as A").clicked() {
                self.select_a(s);
                ui.close();
            }
            if ui.button("Set as B").clicked() {
                self.select_b(s);
                ui.close();
            }
            if let Some(it) = &item
                && ui.button("Show file in folder").clicked()
            {
                export::reveal(&it.path);
                ui.close();
            }
            if ui.button("Remove this source").clicked() {
                self.remove_source(s);
                ui.close();
            }
        });
    }

    /// In position matching, warn when the files at this position have different names.
    fn name_mismatch(&self) -> Option<String> {
        if self.session.grouping != Grouping::ByIndex {
            return None;
        }
        let c = self.session.comparisons.get(self.cur)?;
        let names: Vec<String> = c.items.iter().flatten().map(|i| Self::file_stem(&i.path).to_lowercase()).collect();
        if names.windows(2).all(|w| w[0] == w[1]) {
            return None;
        }
        let list = c
            .items
            .iter()
            .enumerate()
            .map(|(s, i)| {
                format!(
                    "{} {}: {}",
                    s + 1,
                    self.session.sources[s].name,
                    i.as_ref().map(|i| Self::file_name(&i.path)).unwrap_or_else(|| "(none)".into())
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        Some(format!("Matching by position, and these files have different names:\n{list}\n\nPress M to match by name instead."))
    }

    fn readout(&self) -> Option<String> {
        let h = self.hover.as_ref()?;
        let (canvas, sizes) = self.canvas()?;
        let _ = canvas;
        let value = |s: usize| -> Option<(u32, u32, String)> {
            let (d, _) = self.ready(s)?;
            let sz = sizes.get(s).copied().flatten()?;
            if h.canvas.x < 0.0 || h.canvas.y < 0.0 || h.canvas.x >= sz.x || h.canvas.y >= sz.y {
                return None;
            }
            let x = (h.canvas.x * d.width as f32 / sz.x) as u32;
            let y = (h.canvas.y * d.height as f32 / sz.y) as u32;
            let v = match d.pixel(x, y) {
                Some(v) => v.format(d.has_alpha),
                // Being read again (`request_pixels`).
                None if d.pixels.is_none() => "…".to_string(),
                None => return None,
            };
            Some((x, y, v))
        };
        let mut parts = Vec::new();
        match self.prefs.mode {
            Mode::Slider | Mode::Diff => {
                if let Some((x, y, v)) = value(self.a) {
                    parts.push(format!("({x}, {y})  A {v}"));
                }
                if let Some((x, y, v)) = value(self.b) {
                    parts.push(if parts.is_empty() { format!("({x}, {y})  B {v}") } else { format!("B {v}") });
                }
            }
            _ => {
                if let Some((x, y, v)) = value(h.source) {
                    parts.push(format!("({x}, {y})  {v}"));
                }
            }
        }
        (!parts.is_empty()).then(|| parts.join("   "))
    }

    fn list_panel(&mut self, ctx: &egui::Context) {
        if self.session.is_empty() || !self.prefs.show_list {
            return;
        }
        let screen = ctx.content_rect();
        let height = screen.height() - self.nav_h - 16.0;
        egui::Area::new(egui::Id::unique("list"))
            .anchor(Align2::LEFT_TOP, [8.0, 8.0])
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::new().fill(PANEL_BG).inner_margin(8).corner_radius(6.0).show(ui, |ui| {
                    ui.set_width(LIST_W - 16.0);
                    ui.set_height(height - 16.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(format!("Comparisons ({})", self.session.comparisons.len())).strong());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("×").on_hover_text("Hide (L)").clicked() {
                                self.prefs.show_list = false;
                            }
                        });
                    });
                    ui.add(egui::TextEdit::singleline(&mut self.list_filter).hint_text("Filter by name…").desired_width(f32::INFINITY));
                    let filter = self.list_filter.to_lowercase();
                    let idx: Vec<usize> = (0..self.session.comparisons.len())
                        .filter(|&i| filter.is_empty() || self.session.comparisons[i].key.to_lowercase().contains(&filter))
                        .collect();
                    let row_h = 22.0;
                    let mut area = egui::ScrollArea::vertical().auto_shrink(false);
                    if self.list_scroll_to {
                        self.list_scroll_to = false;
                        if let Some(p) = idx.iter().position(|&i| i == self.cur) {
                            let spacing = ui.spacing().item_spacing.y;
                            let target = p as f32 * (row_h + spacing) - (height * 0.4);
                            area = area.vertical_scroll_offset(target.max(0.0));
                        }
                    }
                    let mut jump = None;
                    area.show_rows(ui, row_h, idx.len(), |ui, range| {
                        for &i in &idx[range] {
                            let c = &self.session.comparisons[i];
                            ui.horizontal(|ui| {
                                ui.set_height(row_h);
                                let mut job = egui::text::LayoutJob::default();
                                job.append(&format!("{:>5}  ", i + 1), 0.0, egui::TextFormat {
                                    color: Color32::from_gray(130),
                                    font_id: egui::FontId::monospace(13.0),
                                    ..Default::default()
                                });
                                let key = if c.key.is_empty() { "(files)" } else { c.key.as_str() };
                                job.append(key, 0.0, egui::TextFormat { color: Color32::from_gray(225), ..Default::default() });
                                job.append("   ", 0.0, Default::default());
                                for it in &c.items {
                                    let (ch, col) = if it.is_some() { ("●", Color32::from_gray(190)) } else { ("○", Color32::from_rgb(220, 90, 90)) };
                                    job.append(ch, 0.0, egui::TextFormat { color: col, font_id: egui::FontId::monospace(11.0), ..Default::default() });
                                }
                                let missing = c.items.iter().filter(|i| i.is_none()).count();
                                let r = ui.add(egui::Button::selectable(i == self.cur, job).truncate());
                                let r = if missing > 0 {
                                    r.on_hover_text(format!("{missing} source(s) have no image here"))
                                } else {
                                    r
                                };
                                if r.clicked() {
                                    jump = Some(i);
                                }
                            });
                        }
                    });
                    if let Some(i) = jump {
                        self.go(i as isize);
                    }
                });
            });
    }

    fn help_window(&mut self, ctx: &egui::Context) {
        if !self.show_help {
            return;
        }
        let mut open = true;
        egui::Window::new("Keyboard and mouse")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                egui::Grid::new("help_keys").num_columns(2).spacing([24.0, 5.0]).striped(true).show(ui, |ui| {
                    for (k, d) in SHORTCUTS {
                        ui.label(RichText::new(*k).monospace().strong());
                        ui.label(*d);
                        ui.end_row();
                    }
                });
                ui.add_space(6.0);
                ui.label(
                    RichText::new(format!(
                        "Captures: {}\nCopies: {}",
                        export::captures_dir().display(),
                        export::copies_dir().display()
                    ))
                    .color(Color32::from_gray(150)),
                );
            });
        if !open {
            self.show_help = false;
        }
    }

    fn toasts_ui(&mut self, ctx: &egui::Context) {
        while let Ok(m) = self.toast_rx.try_recv() {
            self.toast(m);
        }
        let life = |m: &str| Duration::from_millis(2600 + 45 * m.len() as u64);
        self.toasts.retain(|(m, t)| t.elapsed() < life(m));
        if self.toasts.is_empty() {
            return;
        }
        egui::Area::new(egui::Id::unique("toasts"))
            .anchor(Align2::CENTER_BOTTOM, [0.0, -(self.nav_h + 16.0)])
            .order(egui::Order::Tooltip)
            .interactable(false)
            .show(ctx, |ui| {
                for (m, t) in self.toasts.iter().rev().take(4).rev() {
                    let end = life(m).as_secs_f32();
                    let a = 1.0 - ((t.elapsed().as_secs_f32() - (end - 0.6)).max(0.0) / 0.6).min(1.0);
                    egui::Frame::new()
                        .fill(Color32::from_black_alpha((220.0 * a) as u8))
                        .inner_margin(egui::Margin::symmetric(16, 8))
                        .corner_radius(8.0)
                        .show(ui, |ui| {
                            ui.add(
                                egui::Label::new(RichText::new(m).size(17.0).color(Color32::WHITE.gamma_multiply(a)))
                                    .wrap_mode(egui::TextWrapMode::Extend),
                            );
                        });
                }
            });
        ctx.request_repaint_after(Duration::from_millis(50));
    }

    fn drop_ui(&mut self, ctx: &egui::Context) {
        let hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());
        if hovering {
            let screen = ctx.content_rect();
            let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("drop")));
            painter.rect_filled(screen, 0.0, Color32::from_black_alpha(160));
            let msg = if self.session.is_empty() {
                "Drop to compare"
            } else if self.session.is_folders() {
                "Drop folders to add them as sources (files start a new comparison)"
            } else {
                "Drop images to add them (folders start a new comparison)"
            };
            painter.text(screen.center(), Align2::CENTER_CENTER, msg, egui::FontId::proportional(28.0), Color32::WHITE);
        }
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).filter(|p| !p.as_os_str().is_empty()).collect());
        if !dropped.is_empty() {
            self.add_paths(dropped);
        }
    }

    fn update_title(&mut self, ctx: &egui::Context) {
        let t = match self.session.comparisons.get(self.cur) {
            Some(c) if self.session.comparisons.len() > 1 => {
                format!("img-ab — {} ({}/{})", c.key, self.cur + 1, self.session.comparisons.len())
            }
            _ => "img-ab".to_string(),
        };
        if t != self.title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(t.clone()));
            self.title = t;
        }
    }
}

fn human_bytes(b: u64) -> String {
    let b = b as f64;
    if b >= 1024.0 * 1024.0 {
        format!("{:.1} MB", b / 1024.0 / 1024.0)
    } else {
        format!("{:.0} KB", b / 1024.0)
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.tick += 1;
        if self.first_frame {
            // On the monitor the window was restored to.
            self.first_frame = false;
            if self.prefs.fullscreen {
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));
            }
        }
        let placement = Placement::track(self.placement, &ctx);
        if placement != self.placement || ctx.input(|i| !i.events.is_empty()) {
            self.placement = placement;
            self.save_by = Some(Instant::now() + SAVE_AFTER + Duration::from_millis(100));
        }
        // eframe saves after a frame, so make sure there is one. Ask on every
        // frame until then: egui forgets a delayed repaint when another frame
        // comes first.
        if let Some(t) = self.save_by {
            match t.checked_duration_since(Instant::now()) {
                Some(wait) => ctx.request_repaint_after(wait),
                None => self.save_by = None,
            }
        }
        while let Ok(paths) = self.ipc_rx.try_recv() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            self.add_paths(paths);
        }
        self.drop_ui(&ctx);
        self.handle_keys(&ctx);
        if self.want_dirty {
            self.update_wanted();
        }
        self.poll_watch(&ctx);
        self.poll_update(&ctx);
        self.poll_loader();
        if self.want_dirty {
            self.update_wanted();
        }
        self.touch_current();
        self.poll_pixels();
        self.request_pixels(&ctx);

        egui::CentralPanel::default().frame(egui::Frame::new().fill(Color32::from_gray(18))).show(ui, |ui| {
            self.view_ui(ui);
        });
        self.navigator(&ctx);
        self.list_panel(&ctx);
        self.info_overlay(&ctx);
        self.help_window(&ctx);
        self.update_banner(&ctx);
        self.toasts_ui(&ctx);
        self.update_title(&ctx);
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        self.remember(true);
        eframe::set_value(storage, PREFS_KEY, &self.prefs);
        eframe::set_value(storage, RECENT_KEY, &self.recent);
        if let Some(p) = &self.placement {
            eframe::set_value(storage, state::WINDOW_KEY, p);
        }
    }

    fn auto_save_interval(&self) -> Duration {
        SAVE_AFTER
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [BG_GRAY, BG_GRAY, BG_GRAY, 1.0]
    }
}
