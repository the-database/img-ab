//! Turning dropped files and folders into sources and comparisons.
//!
//! A *source* is one column of the comparison (a folder, a single file, or a
//! slow.pics source name). A *comparison* is one row: at most one image per
//! source. A source with no image in a row is a gap, never a shift.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub const IMAGE_EXTS: &[&str] = &[
    "png", "jpg", "jpeg", "jpe", "jfif", "webp", "gif", "bmp", "tif", "tiff", "tga", "qoi", "exr",
    "hdr", "dds", "ico", "pbm", "pgm", "ppm", "pam", "pnm", "jxl",
];

pub fn is_image(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .map(|e| IMAGE_EXTS.contains(&e.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

/// Case-insensitive natural order: "img2" < "img10".
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if a[i].is_ascii_digit() && b[j].is_ascii_digit() {
            let si = i;
            while i < a.len() && a[i].is_ascii_digit() {
                i += 1;
            }
            let sj = j;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            let na = trim_zeros(&a[si..i]);
            let nb = trim_zeros(&b[sj..j]);
            let ord = na.len().cmp(&nb.len()).then_with(|| na.cmp(nb));
            if ord != Ordering::Equal {
                return ord;
            }
            let ord = (i - si).cmp(&(j - sj));
            if ord != Ordering::Equal {
                return ord;
            }
        } else {
            let ca = a[i].to_ascii_lowercase();
            let cb = b[j].to_ascii_lowercase();
            if ca != cb {
                return ca.cmp(&cb);
            }
            i += 1;
            j += 1;
        }
    }
    (a.len() - i).cmp(&(b.len() - j)).then_with(|| a.cmp(b))
}

fn trim_zeros(d: &[u8]) -> &[u8] {
    let n = d.iter().take_while(|&&c| c == b'0').count();
    &d[n.min(d.len().saturating_sub(1))..]
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

fn stem(name: &str) -> &str {
    match name.rfind('.') {
        Some(i) if i > 0 => &name[..i],
        _ => name,
    }
}

/// Image files directly inside `dir`, in natural order.
pub fn list_images(dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = match std::fs::read_dir(dir) {
        Ok(rd) => rd
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
            .map(|e| e.path())
            .filter(|p| is_image(p))
            .collect(),
        Err(_) => Vec::new(),
    };
    out.sort_by(|a, b| natural_cmp(&file_name(a), &file_name(b)));
    out
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub enum Grouping {
    /// Loose files: one comparison holding every file.
    Files,
    /// One folder, browsed image by image.
    SingleFolder,
    /// Several folders, matched by file name (without extension).
    ByName,
    /// Several folders, matched by position (Nth file of each folder).
    ByIndex,
    /// One folder of `<frame><source>` files, e.g. a slow.pics download.
    ByPrefix,
}

impl Grouping {
    pub fn label(self) -> &'static str {
        match self {
            Grouping::Files => "Loose files",
            Grouping::SingleFolder => "One folder",
            Grouping::ByName => "Same file name",
            Grouping::ByIndex => "Position in folder",
            Grouping::ByPrefix => "Filename prefix (slow.pics)",
        }
    }
    pub fn explain(self) -> &'static str {
        match self {
            Grouping::Files => "Every dropped file is one source; there is a single comparison.",
            Grouping::SingleFolder => "Each image in the folder is its own comparison.",
            Grouping::ByName => {
                "Each folder is a source. Files with the same name (ignoring extension) are compared; a folder without that file shows as missing."
            }
            Grouping::ByIndex => {
                "Each folder is a source. The Nth file of every folder is compared, whatever its name (the original img-ab behaviour)."
            }
            Grouping::ByPrefix => {
                "One folder holding every source. Files are grouped by their shared prefix (frame), and the rest of the name is the source, like a slow.pics download."
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct Source {
    pub name: String,
    /// Folder for folder sources; the file itself for loose files.
    pub location: Option<PathBuf>,
    /// How many images this source has across all comparisons.
    pub count: usize,
}

#[derive(Clone, Debug)]
pub struct Item {
    pub path: PathBuf,
    /// 0-based position of this image within its source (folder order).
    pub pos: usize,
    /// Extra per-image note, e.g. the frame type from slow.pics names.
    pub note: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Comparison {
    pub key: String,
    pub items: Vec<Option<Item>>,
}

#[derive(Clone, Debug)]
pub struct Session {
    pub folders: Vec<PathBuf>,
    pub files: Vec<PathBuf>,
    pub grouping: Grouping,
    pub available: Vec<Grouping>,
    pub sources: Vec<Source>,
    pub comparisons: Vec<Comparison>,
}

impl Session {
    pub fn is_empty(&self) -> bool {
        self.sources.is_empty()
    }

    pub fn is_folders(&self) -> bool {
        !self.folders.is_empty()
    }

    pub fn from_files(files: Vec<PathBuf>) -> Session {
        let mut files: Vec<PathBuf> = files.into_iter().filter(|p| is_image(p)).collect();
        dedup_keep_order(&mut files);
        let names = disambiguate(&files);
        let sources = files
            .iter()
            .zip(names)
            .map(|(p, name)| Source { name, location: Some(p.clone()), count: 1 })
            .collect();
        let items = files.iter().map(|p| Some(Item { path: p.clone(), pos: 0, note: None })).collect();
        Session {
            folders: Vec::new(),
            files: files.clone(),
            grouping: Grouping::Files,
            available: vec![Grouping::Files],
            sources,
            comparisons: if files.is_empty() { vec![] } else { vec![Comparison { key: String::new(), items }] },
        }
    }

    /// Build from folders; `prefer` keeps the user's grouping when it still applies.
    pub fn from_folders(folders: Vec<PathBuf>, prefer: Option<Grouping>) -> Session {
        let mut folders = folders;
        dedup_keep_order(&mut folders);
        let lists: Vec<Vec<PathBuf>> = folders.iter().map(|f| list_images(f)).collect();

        let (available, default) = if folders.len() == 1 {
            if prefix_groups(&lists[0]).is_some() {
                (vec![Grouping::ByPrefix, Grouping::SingleFolder], Grouping::ByPrefix)
            } else {
                (vec![Grouping::SingleFolder], Grouping::SingleFolder)
            }
        } else {
            let d = if name_overlap(&lists) >= 0.5 { Grouping::ByName } else { Grouping::ByIndex };
            (vec![Grouping::ByName, Grouping::ByIndex], d)
        };
        let grouping = prefer.filter(|g| available.contains(g)).unwrap_or(default);
        let (sources, comparisons) = build(&folders, &lists, grouping);
        Session { folders, files: Vec::new(), grouping, available, sources, comparisons }
    }

    pub fn regroup(&self, grouping: Grouping) -> Session {
        if self.is_folders() {
            Session::from_folders(self.folders.clone(), Some(grouping))
        } else {
            self.clone()
        }
    }

    /// Re-read the folders from disk (or re-check the files).
    pub fn rescan(&self) -> Session {
        if self.is_folders() {
            Session::from_folders(self.folders.clone(), Some(self.grouping))
        } else {
            Session::from_files(self.files.iter().filter(|p| p.exists()).cloned().collect())
        }
    }

    /// Remove one source (a folder or a loose file).
    pub fn without_source(&self, idx: usize) -> Session {
        if self.is_folders() && self.grouping != Grouping::ByPrefix {
            let mut f = self.folders.clone();
            if idx < f.len() {
                f.remove(idx);
            }
            Session::from_folders(f, Some(self.grouping))
        } else if !self.is_folders() {
            let mut f = self.files.clone();
            if idx < f.len() {
                f.remove(idx);
            }
            Session::from_files(f)
        } else {
            // slow.pics sources live in one folder: drop the column only.
            let mut s = self.clone();
            if idx < s.sources.len() {
                s.sources.remove(idx);
                for c in &mut s.comparisons {
                    c.items.remove(idx);
                }
                s.comparisons.retain(|c| c.items.iter().any(|i| i.is_some()));
            }
            s
        }
    }

    pub fn find_key(&self, key: &str) -> Option<usize> {
        self.comparisons.iter().position(|c| c.key == key)
    }
}

/// Add dropped paths to the current session, like img-ab: folders add
/// folders to a folder session, files add files to a file session; a drop of
/// the other kind starts over. A mixed drop expands folders into their files.
/// `matching` is how the user last chose to match folders; it applies when the
/// session has no such choice of its own yet.
pub fn add_paths(current: &Session, paths: Vec<PathBuf>, matching: Option<Grouping>) -> Option<Session> {
    let paths: Vec<PathBuf> = paths.into_iter().filter(|p| p.exists()).collect();
    if paths.is_empty() {
        return None;
    }
    let all_dirs = paths.iter().all(|p| p.is_dir());
    if all_dirs {
        let mut folders = if current.is_folders() { current.folders.clone() } else { Vec::new() };
        folders.extend(paths);
        if current.folders.len() > 1 {
            return Some(Session::from_folders(folders, Some(current.grouping)));
        }
        let s = Session::from_folders(folders, matching);
        // Matching by name is no use when no name is shared.
        if s.grouping == Grouping::ByName && !s.comparisons.iter().any(|c| c.items.iter().flatten().count() > 1) {
            return Some(Session::from_folders(s.folders, None));
        }
        return Some(s);
    }
    let mut files = if !current.is_folders() { current.files.clone() } else { Vec::new() };
    for p in paths {
        if p.is_dir() {
            files.extend(list_images(&p));
        } else if is_image(&p) {
            files.push(p);
        }
    }
    if files.is_empty() {
        return None;
    }
    Some(Session::from_files(files))
}

fn dedup_keep_order(v: &mut Vec<PathBuf>) {
    let mut seen = std::collections::HashSet::new();
    v.retain(|p| seen.insert(p.clone()));
}

/// Short unique names for paths: the last component, plus parents as needed.
fn disambiguate(paths: &[PathBuf]) -> Vec<String> {
    let comps: Vec<Vec<String>> = paths
        .iter()
        .map(|p| p.components().rev().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect())
        .collect();
    let mut depth = vec![1usize; paths.len()];
    loop {
        let names: Vec<String> = comps
            .iter()
            .zip(&depth)
            .map(|(c, &d)| {
                let d = d.min(c.len()).max(1);
                c[..d].iter().rev().cloned().collect::<Vec<_>>().join("/")
            })
            .collect();
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for n in &names {
            *counts.entry(n.as_str()).or_default() += 1;
        }
        let mut changed = false;
        for (i, n) in names.iter().enumerate() {
            if counts[n.as_str()] > 1 && depth[i] < comps[i].len() {
                depth[i] += 1;
                changed = true;
            }
        }
        if !changed {
            return names;
        }
    }
}

/// Share of file names (without extension) that appear in at least two folders.
fn name_overlap(lists: &[Vec<PathBuf>]) -> f32 {
    let mut seen: HashMap<String, usize> = HashMap::new();
    for l in lists {
        let mut local = std::collections::HashSet::new();
        for p in l {
            let k = stem(&file_name(p)).to_lowercase();
            if local.insert(k.clone()) {
                *seen.entry(k).or_default() += 1;
            }
        }
    }
    if seen.is_empty() {
        return 0.0;
    }
    seen.values().filter(|&&c| c >= 2).count() as f32 / seen.len() as f32
}

fn build(folders: &[PathBuf], lists: &[Vec<PathBuf>], grouping: Grouping) -> (Vec<Source>, Vec<Comparison>) {
    let names = disambiguate(folders);
    let mut sources: Vec<Source> = folders
        .iter()
        .zip(names)
        .zip(lists)
        .map(|((f, name), l)| Source { name, location: Some(f.clone()), count: l.len() })
        .collect();
    let comparisons = match grouping {
        Grouping::SingleFolder | Grouping::ByIndex => {
            let n = lists.iter().map(|l| l.len()).max().unwrap_or(0);
            (0..n)
                .map(|i| {
                    let items: Vec<Option<Item>> = lists
                        .iter()
                        .map(|l| l.get(i).map(|p| Item { path: p.clone(), pos: i, note: None }))
                        .collect();
                    let key = items
                        .iter()
                        .flatten()
                        .next()
                        .map(|it| file_name(&it.path))
                        .unwrap_or_default();
                    Comparison { key, items }
                })
                .collect()
        }
        Grouping::ByName => {
            let mut index: HashMap<String, (String, Vec<Option<Item>>)> = HashMap::new();
            for (s, l) in lists.iter().enumerate() {
                for (pos, p) in l.iter().enumerate() {
                    let fname = file_name(p);
                    let display = stem(&fname).to_string();
                    let k = display.to_lowercase();
                    let entry = index.entry(k).or_insert_with(|| (display, vec![None; lists.len()]));
                    if entry.1[s].is_none() {
                        entry.1[s] = Some(Item { path: p.clone(), pos, note: None });
                    }
                }
            }
            let mut v: Vec<Comparison> =
                index.into_values().map(|(key, items)| Comparison { key, items }).collect();
            v.sort_by(|a, b| natural_cmp(&a.key, &b.key));
            v
        }
        Grouping::ByPrefix => {
            let groups = prefix_groups(&lists[0]).unwrap_or_default();
            let mut labels: Vec<String> = Vec::new();
            for g in &groups {
                for f in &g.files {
                    if !labels.contains(&f.label) {
                        labels.push(f.label.clone());
                    }
                }
            }
            labels.sort_by(|a, b| natural_cmp(a, b));
            let mut counts = vec![0usize; labels.len()];
            let comps = groups
                .into_iter()
                .map(|g| {
                    let mut items: Vec<Option<Item>> = vec![None; labels.len()];
                    for f in g.files {
                        let s = labels.iter().position(|l| *l == f.label).unwrap();
                        if items[s].is_none() {
                            items[s] = Some(Item { path: f.path, pos: counts[s], note: f.note });
                            counts[s] += 1;
                        }
                    }
                    Comparison { key: g.prefix, items }
                })
                .collect();
            let folder = folders[0].clone();
            sources = labels
                .into_iter()
                .zip(counts)
                .map(|(name, count)| Source { name, location: Some(folder.clone()), count })
                .collect();
            comps
        }
        Grouping::Files => Vec::new(),
    };
    (sources, comparisons)
}

#[derive(Debug, Clone)]
struct PrefixFile {
    path: PathBuf,
    label: String,
    note: Option<String>,
}

#[derive(Debug, Clone)]
struct PrefixGroup {
    prefix: String,
    files: Vec<PrefixFile>,
}

type Splitter = fn(&str) -> Option<(String, String, Option<String>)>;

/// Group one folder's files by a shared filename prefix. Tries the patterns
/// img-ab-sp knew, most specific first, and accepts the first that yields at
/// least two groups of at least two files each.
fn prefix_groups(files: &[PathBuf]) -> Option<Vec<PrefixGroup>> {
    let splitters: [Splitter; 5] = [split_slowpics, split_digits_underscore, split_digits_space, split_timestamp, split_generic];
    for split in splitters {
        if let Some(g) = try_split(files, split) {
            return Some(g);
        }
    }
    None
}

fn try_split(files: &[PathBuf], split: Splitter) -> Option<Vec<PrefixGroup>> {
    let mut groups: Vec<PrefixGroup> = Vec::new();
    let mut idx: HashMap<String, usize> = HashMap::new();
    for p in files {
        let name = file_name(p);
        let (prefix, label, note) = split(stem(&name))?;
        if label.is_empty() {
            return None;
        }
        let gi = *idx.entry(prefix.clone()).or_insert_with(|| {
            groups.push(PrefixGroup { prefix, files: Vec::new() });
            groups.len() - 1
        });
        groups[gi].files.push(PrefixFile { path: p.clone(), label, note });
    }
    if groups.len() < 2 || groups.iter().any(|g| g.files.len() < 2) {
        return None;
    }
    groups.sort_by(|a, b| natural_cmp(&a.prefix, &b.prefix));
    Some(groups)
}

/// slow.pics: `00_00.792 _ 19_(B) FFF` → prefix `00_00.792 _ 19_`, source `FFF`, note `B`.
fn split_slowpics(s: &str) -> Option<(String, String, Option<String>)> {
    for (i, _) in s.char_indices().skip(1) {
        let rest = &s[i..];
        for m in ["(B) ", "(P) ", "(I) "] {
            if let Some(label) = rest.strip_prefix(m) {
                let prefix = s[..i].trim().to_string();
                return Some((prefix, label.trim().to_string(), Some(m[1..2].to_string())));
            }
        }
    }
    None
}

fn leading_digits(s: &str) -> usize {
    s.bytes().take_while(|b| b.is_ascii_digit()).count()
}

/// `006283_[=^_^=] (8.3 Mb_s)` → prefix `006283`.
fn split_digits_underscore(s: &str) -> Option<(String, String, Option<String>)> {
    let n = leading_digits(s);
    if n == 0 || s.as_bytes().get(n) != Some(&b'_') {
        return None;
    }
    Some((s[..n].to_string(), s[n + 1..].trim().to_string(), None))
}

/// `006283 source` → prefix `006283`.
fn split_digits_space(s: &str) -> Option<(String, String, Option<String>)> {
    let n = leading_digits(s);
    if n == 0 || s.as_bytes().get(n) != Some(&b' ') {
        return None;
    }
    Some((s[..n].to_string(), s[n + 1..].trim().to_string(), None))
}

/// `00_00.792 _ 19_source` → prefix `00_00.792 _ 19`.
fn split_timestamp(s: &str) -> Option<(String, String, Option<String>)> {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'_' || b[i] == b':' || b[i] == b'.') {
        i += 1;
    }
    if i == 0 {
        return None;
    }
    let mut j = i;
    while j < b.len() && b[j] == b' ' {
        j += 1;
    }
    if b.get(j) != Some(&b'_') {
        return None;
    }
    j += 1;
    while j < b.len() && b[j] == b' ' {
        j += 1;
    }
    let d = leading_digits(&s[j..]);
    if d == 0 || b.get(j + d) != Some(&b'_') {
        return None;
    }
    Some((s[..j + d].to_string(), s[j + d + 1..].trim().to_string(), None))
}

/// Shortest prefix followed by `_` and a non-digit; else the leading number.
fn split_generic(s: &str) -> Option<(String, String, Option<String>)> {
    let b = s.as_bytes();
    for i in 1..b.len().saturating_sub(1) {
        if b[i] == b'_' && !b[i + 1].is_ascii_digit() {
            return Some((s[..i].to_string(), s[i + 1..].trim().to_string(), None));
        }
    }
    let n = leading_digits(s);
    if n > 0 && n < s.len() {
        return Some((s[..n].to_string(), s[n..].trim_matches(|c: char| c == '_' || c == ' ' || c == '-').to_string(), None));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural() {
        let mut v = vec!["img10.png", "img2.png", "Img1.png", "img02.png"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, vec!["Img1.png", "img2.png", "img02.png", "img10.png"]);
    }

    #[test]
    fn slowpics_split() {
        let r = split_slowpics("00_00.792 _ 19_(B) FFF").unwrap();
        assert_eq!(r.0, "00_00.792 _ 19_");
        assert_eq!(r.1, "FFF");
        assert_eq!(r.2.as_deref(), Some("B"));
    }

    #[test]
    fn prefix_grouping() {
        let files: Vec<PathBuf> = [
            "006283_[=^_^=] (8.3 Mb_s).webp",
            "006283_Source.webp",
            "007000_[=^_^=] (8.3 Mb_s).webp",
            "007000_Source.webp",
        ]
        .iter()
        .map(PathBuf::from)
        .collect();
        let g = prefix_groups(&files).unwrap();
        assert_eq!(g.len(), 2);
        assert_eq!(g[0].prefix, "006283");
        assert_eq!(g[0].files[1].label, "Source");
    }

    #[test]
    fn slowpics_markers_keep_one_source() {
        let files: Vec<PathBuf> = [
            "00_00.792 _ 19_(B) FFF.webp",
            "00_00.792 _ 19_(P) GGG.webp",
            "00_01.500 _ 36_(I) FFF.webp",
            "00_01.500 _ 36_(B) GGG.webp",
        ]
        .iter()
        .map(PathBuf::from)
        .collect();
        let g = prefix_groups(&files).unwrap();
        assert_eq!(g.len(), 2);
        let labels: Vec<_> = g[1].files.iter().map(|f| f.label.as_str()).collect();
        assert_eq!(labels, vec!["FFF", "GGG"]);
    }

    #[test]
    fn disambiguates() {
        let p = vec![PathBuf::from("a/x/out"), PathBuf::from("b/y/out"), PathBuf::from("c/z")];
        assert_eq!(disambiguate(&p), vec!["x/out", "y/out", "z"]);
    }
}
