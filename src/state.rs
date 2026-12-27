//! What is remembered between runs, besides the plain settings in `Prefs`:
//! where the window was and what was compared recently.

use std::path::{Path, PathBuf};

use eframe::egui::{self, Pos2, Rect, Vec2};

use crate::scan::{Grouping, Session};

/// Use this folder for the settings, and run apart from any other img-ab
/// window, instead of the usual ones. For testing.
const DATA_DIR_VAR: &str = "IMG_AB_DATA_DIR";

pub fn data_dir_override() -> Option<PathBuf> {
    std::env::var_os(DATA_DIR_VAR).map(PathBuf::from)
}

pub fn settings_file() -> Option<PathBuf> {
    let dir = data_dir_override().or_else(|| eframe::storage_dir("img-ab"))?;
    Some(dir.join("app.ron"))
}

/// Read one saved value before eframe has opened its storage.
pub fn read_early<T: serde::de::DeserializeOwned>(key: &str) -> Option<T> {
    let text = std::fs::read_to_string(settings_file()?).ok()?;
    let kv: std::collections::HashMap<String, String> = ron::from_str(&text).ok()?;
    ron::from_str(kv.get(key)?).ok()
}

/// The key eframe restores the window from.
pub const WINDOW_KEY: &str = "window";
const DEFAULT_SIZE: Vec2 = Vec2::new(1280.0, 800.0);

/// The window placement in the form eframe restores (`WindowSettings` in
/// egui-winit), so that it creates the window in place and moves it back into
/// view when its monitor is gone. eframe's own saving isn't used: it keeps the
/// last normal position while the window is maximized or fullscreen, so moving
/// the window to another monitor in that state would be forgotten.
#[derive(Clone, Copy, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
pub struct Placement {
    normal_geometry: Geometry,
    /// Always false: `Prefs::fullscreen` is applied once the window is up, so
    /// leaving fullscreen returns to a maximized window if it was one.
    fullscreen: bool,
    maximized: bool,
}

#[derive(Clone, Copy, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
struct Geometry {
    outer_position_pixels: Option<Pos2>,
    scale_factor: f32,
    inner_size_points: Vec2,
}

impl Placement {
    /// The placement now, given the last one. None when it can't be told.
    pub fn track(last: Option<Placement>, ctx: &egui::Context) -> Option<Placement> {
        let ppp = ctx.pixels_per_point();
        ctx.input(|i| {
            let v = i.viewport();
            if v.minimized == Some(true) {
                return last;
            }
            let (Some(outer), Some(inner)) = (v.outer_rect, v.inner_rect) else { return last };
            Some(Self::next(
                last,
                Rect::from_min_max(outer.min * ppp, outer.max * ppp),
                inner.size(),
                v.native_pixels_per_point.unwrap_or(1.0),
                ppp,
                v.fullscreen == Some(true),
                v.maximized == Some(true),
            ))
        })
    }

    fn next(last: Option<Placement>, outer_px: Rect, inner: Vec2, scale: f32, ppp: f32, fullscreen: bool, maximized: bool) -> Placement {
        let normal_geometry = if !fullscreen && !maximized {
            Geometry { outer_position_pixels: Some(outer_px.min.round()), scale_factor: scale, inner_size_points: inner }
        } else {
            // The window covers its monitor. Keep the normal position if it is
            // on that monitor, else move it there.
            let here = |g: &Geometry| {
                g.outer_position_pixels
                    .is_some_and(|p| outer_px.contains(Rect::from_min_size(p, g.inner_size_points * ppp).center()))
            };
            match last.map(|l| l.normal_geometry) {
                Some(g) if here(&g) => g,
                g => {
                    let size = g.map_or(DEFAULT_SIZE, |g| g.inner_size_points).min(outer_px.size() / ppp * 0.9);
                    let pos = outer_px.center() - size * ppp * 0.5;
                    Geometry { outer_position_pixels: Some(pos.round()), scale_factor: scale, inner_size_points: size }
                }
            }
        };
        Placement { normal_geometry, fullscreen: false, maximized }
    }
}

const MAX_RECENT: usize = 10;

/// A comparison that was open, and where it was left.
#[derive(Clone, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
pub struct Recent {
    pub label: String,
    pub folders: bool,
    pub paths: Vec<PathBuf>,
    pub grouping: Grouping,
    pub key: String,
    pub index: usize,
    pub a: String,
    pub b: String,
}

impl Recent {
    pub fn of(s: &Session, cur: usize, a: usize, b: usize) -> Option<Recent> {
        if s.is_empty() {
            return None;
        }
        let paths = if s.is_folders() { s.folders.clone() } else { s.files.clone() };
        let names: Vec<String> = if s.is_folders() && s.folders.len() == 1 {
            vec![s.folders[0].file_name().map_or_else(|| s.folders[0].display().to_string(), |n| n.to_string_lossy().into_owned())]
        } else {
            s.sources.iter().map(|x| x.name.clone()).collect()
        };
        let mut label = names.iter().take(4).map(|n| shorten(n, 40)).collect::<Vec<_>>().join("  |  ");
        if names.len() > 4 {
            label.push_str(&format!("  +{} more", names.len() - 4));
        }
        let name = |i: usize| s.sources.get(i).map(|x| x.name.clone()).unwrap_or_default();
        Some(Recent {
            label,
            folders: s.is_folders(),
            paths,
            grouping: s.grouping,
            key: s.comparisons.get(cur).map(|c| c.key.clone()).unwrap_or_default(),
            index: cur,
            a: name(a),
            b: name(b),
        })
    }

    /// Read it from disk again. None when nothing of it is left.
    pub fn open(&self) -> Option<Session> {
        let paths: Vec<PathBuf> = self.paths.iter().filter(|p| p.exists()).cloned().collect();
        let s = if self.folders { Session::from_folders(paths, Some(self.grouping)) } else { Session::from_files(paths) };
        (!s.comparisons.is_empty()).then_some(s)
    }

    /// The folder it is in, to tell apart entries with the same names.
    pub fn place(&self) -> String {
        self.paths.first().and_then(|p| p.parent()).unwrap_or(Path::new("")).display().to_string()
    }
}

fn shorten(s: &str, max: usize) -> String {
    if s.chars().count() <= max { s.to_string() } else { s.chars().take(max - 1).chain(['…']).collect() }
}

/// Put `r` first. `replace_first` when the first entry is the same comparison
/// before a change, such as an added folder.
pub fn remember(list: &mut Vec<Recent>, r: Recent, replace_first: bool) {
    if replace_first && !list.is_empty() {
        list.remove(0);
    }
    list.retain(|x| x.paths != r.paths);
    list.insert(0, r);
    list.truncate(MAX_RECENT);
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEFT: Rect = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(2560.0, 1440.0));
    const RIGHT: Rect = Rect::from_min_max(Pos2::new(2560.0, -465.0), Pos2::new(4000.0, 2095.0));

    fn windowed() -> Placement {
        let outer = Rect::from_min_size(Pos2::new(100.0, 50.0), Vec2::new(1016.0, 739.0));
        Placement::next(None, outer, Vec2::new(1000.0, 700.0), 1.0, 1.0, false, false)
    }

    #[test]
    fn covering_the_same_monitor_keeps_the_normal_position() {
        let w = windowed();
        assert_eq!(Placement::next(Some(w), LEFT, LEFT.size(), 1.0, 1.0, true, false), w);
        let m = Placement::next(Some(w), LEFT.expand(8.0), LEFT.size(), 1.0, 1.0, false, true);
        assert!(m.maximized);
        assert_eq!(m.normal_geometry, w.normal_geometry);
    }

    #[test]
    fn covering_another_monitor_moves_the_normal_position_there() {
        for (fullscreen, maximized) in [(true, false), (false, true)] {
            let p = Placement::next(Some(windowed()), RIGHT, RIGHT.size(), 1.0, 1.0, fullscreen, maximized);
            let g = p.normal_geometry;
            assert!(RIGHT.contains_rect(Rect::from_min_size(g.outer_position_pixels.unwrap(), g.inner_size_points)));
            assert_eq!(g.inner_size_points, Vec2::new(1000.0, 700.0));
        }
    }

    fn recent(p: &str) -> Recent {
        Recent {
            label: p.into(),
            folders: true,
            paths: vec![p.into()],
            grouping: Grouping::ByName,
            key: String::new(),
            index: 0,
            a: String::new(),
            b: String::new(),
        }
    }

    #[test]
    fn recents_are_unique_newest_first_and_capped() {
        let mut l = Vec::new();
        for i in 0..12 {
            remember(&mut l, recent(&i.to_string()), false);
        }
        assert_eq!(l.len(), MAX_RECENT);
        remember(&mut l, recent("5"), false);
        assert_eq!((l[0].label.as_str(), l[1].label.as_str(), l.len()), ("5", "11", MAX_RECENT));
        // The open comparison grew: its entry is replaced, not added to.
        remember(&mut l, recent("5+6"), true);
        assert_eq!((l[0].label.as_str(), l[1].label.as_str()), ("5+6", "11"));
    }
}
