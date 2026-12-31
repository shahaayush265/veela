use crossbeam_channel::{Receiver, Sender, bounded};
use gpui::{RenderImage, ScrollHandle, img, point, prelude::*, px, rgb, rgba};
use image::{Frame, RgbaImage};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use vl_ffmpeg::ThumbnailExtractor;

use crate::online;
use crate::qol::natural_cmp;
use crate::text_input::TextInputState;

const VIDEO_EXTS: &[&str] = &[
    "mp4", "mkv", "webm", "mov", "avi", "m4v", "ts", "m2ts", "flv", "wmv", "mpg", "mpeg", "m3u",
    "m3u8", "mp3", "flac", "ogg", "wav", "m4a",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum HomeSortField {
    Name,
    Size,
    Modified,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum HomeViewMode {
    Grid,
    List,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HomeSort {
    pub field: HomeSortField,
    pub ascending: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct PersistedHomeState {
    last_dir: Option<PathBuf>,
    view_mode: HomeViewMode,
    sort: HomeSort,
}

fn user_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

fn home_state_path() -> Option<PathBuf> {
    let home = user_home_dir()?;
    Some(home.join(".config").join("veela").join("home_state.json"))
}

fn load_home_state() -> Option<PersistedHomeState> {
    let path = home_state_path()?;
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

fn save_home_state(dir: &Path, view_mode: HomeViewMode, sort: HomeSort) {
    let Some(path) = home_state_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let state = PersistedHomeState {
        last_dir: Some(dir.to_path_buf()),
        view_mode,
        sort,
    };
    if let Ok(json) = serde_json::to_string(&state) {
        let _ = std::fs::write(path, json);
    }
}

impl Default for HomeSort {
    fn default() -> Self {
        Self {
            field: HomeSortField::Name,
            ascending: true,
        }
    }
}

impl HomeSort {
    pub fn toggle(&mut self, field: HomeSortField) {
        if self.field == field {
            self.ascending = !self.ascending;
        } else {
            self.field = field;
            self.ascending = true;
        }
    }
}

#[derive(Debug, Clone)]
pub struct HomeEntry {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
    pub size_bytes: u64,
    pub modified: Option<SystemTime>,
    pub size_label: String,
    pub modified_label: String,
}

#[derive(Debug, Clone)]
pub struct DriveEntry {
    pub label: String,
    pub path: Option<PathBuf>,
    pub device: Option<String>,
    pub size: Option<String>,
}

struct MountDone {
    label: String,
    result: Result<PathBuf, String>,
}

struct PosterJob {
    epoch: u64,
    path: PathBuf,
    query: String,
}

struct PosterDone {
    epoch: u64,
    path: PathBuf,
    image: Option<Arc<RenderImage>>,
}

struct ThumbJob {
    epoch: u64,
    path: PathBuf,
}

#[derive(Debug, Clone, Default)]
pub struct ThumbMeta {
    pub duration_label: Option<String>,
    pub res_tag: Option<String>,
}

struct ThumbDone {
    epoch: u64,
    path: PathBuf,
    image: Option<Arc<RenderImage>>,
    meta: ThumbMeta,
}

pub struct HomeViewState {
    pub current_dir: PathBuf,
    history: Vec<PathBuf>,
    history_pos: usize,
    pub entries: Vec<HomeEntry>,
    pub filtered: Vec<usize>,
    pub selected: usize,
    pub filter: String,
    pub filter_editing: bool,
    pub filter_input_state: TextInputState,
    pub path_editing: bool,
    pub path_input_state: TextInputState,
    pub pinned_dirs: Vec<PathBuf>,
    pub sort: HomeSort,
    pub view_mode: HomeViewMode,
    pub show_all_files: bool,
    pub context_menu: Option<(f32, f32, usize)>,
    pub context_menu_opened_at: Option<Instant>,
    pub scroll_handle: ScrollHandle,
    type_seek_buf: String,
    type_seek_at: Option<Instant>,
    thumbs: HashMap<PathBuf, Option<Arc<RenderImage>>>,
    posters: HashMap<PathBuf, Option<Arc<RenderImage>>>,
    metas: HashMap<PathBuf, ThumbMeta>,
    thumb_gen: Arc<AtomicU64>,
    thumb_tx: Sender<ThumbJob>,
    thumb_rx: Receiver<ThumbDone>,
    poster_tx: Sender<PosterJob>,
    poster_rx: Receiver<PosterDone>,
    mount_tx: Sender<MountDone>,
    mount_rx: Receiver<MountDone>,
    pub drives: Vec<DriveEntry>,
}

impl HomeViewState {
    pub fn new(initial_dir: PathBuf) -> Self {
        let persisted = load_home_state();
        let initial_view_mode = persisted
            .as_ref()
            .map(|p| p.view_mode)
            .unwrap_or(HomeViewMode::Grid);
        let initial_sort = persisted.as_ref().map(|p| p.sort).unwrap_or_default();
        let dir = if initial_dir.is_dir() {
            initial_dir
        } else if let Some(last) = persisted.and_then(|p| p.last_dir).filter(|p| p.is_dir()) {
            last
        } else {
            default_home_dir()
        };
        let (job_tx, job_rx) = bounded::<ThumbJob>(256);
        let (done_tx, done_rx) = bounded::<ThumbDone>(128);
        let (poster_tx, poster_rx) = bounded::<PosterJob>(64);
        let (poster_done_tx, poster_done_rx) = bounded::<PosterDone>(64);
        let (mount_tx, mount_rx) = bounded::<MountDone>(8);
        let thumb_gen = Arc::new(AtomicU64::new(1));

        for idx in 0..4 {
            let rx = poster_rx.clone();
            let tx = poster_done_tx.clone();
            let gen_ref = Arc::clone(&thumb_gen);
            let _ = thread::Builder::new()
                .name(format!("vl-home-poster-{idx}"))
                .spawn(move || {
                    while let Ok(job) = rx.recv() {
                        if job.epoch != gen_ref.load(Ordering::Acquire) {
                            continue;
                        }
                        let image = load_poster_image(&job.query);
                        let _ = tx.try_send(PosterDone {
                            epoch: job.epoch,
                            path: job.path,
                            image,
                        });
                    }
                });
        }

        for idx in 0..2 {
            let rx = job_rx.clone();
            let tx = done_tx.clone();
            let gen_ref = Arc::clone(&thumb_gen);
            let _ = thread::Builder::new()
                .name(format!("vl-home-thumb-{idx}"))
                .spawn(move || {
                    while let Ok(job) = rx.recv() {
                        if job.epoch != gen_ref.load(Ordering::Acquire) {
                            continue;
                        }
                        let (image, meta) = extract_thumb_with_meta(&job.path);
                        let _ = tx.try_send(ThumbDone {
                            epoch: job.epoch,
                            path: job.path,
                            image,
                            meta,
                        });
                    }
                });
        }

        let mut s = Self {
            current_dir: dir.clone(),
            history: vec![dir.clone()],
            history_pos: 0,
            entries: Vec::new(),
            filtered: Vec::new(),
            selected: 0,
            filter: String::new(),
            filter_editing: false,
            filter_input_state: TextInputState::default(),
            path_editing: false,
            path_input_state: TextInputState::default(),
            pinned_dirs: load_pinned_dirs(),
            sort: initial_sort,
            view_mode: initial_view_mode,
            show_all_files: false,
            context_menu: None,
            context_menu_opened_at: None,
            scroll_handle: ScrollHandle::new(),
            type_seek_buf: String::new(),
            type_seek_at: None,
            thumbs: HashMap::new(),
            posters: HashMap::new(),
            metas: HashMap::new(),
            thumb_gen,
            thumb_tx: job_tx,
            thumb_rx: done_rx,
            poster_tx,
            poster_rx: poster_done_rx,
            mount_tx,
            mount_rx,
            drives: all_drives(),
        };
        s.reload();
        s
    }

    pub fn navigate(&mut self, dir: PathBuf) {
        if !dir.is_dir() {
            return;
        }
        if self.current_dir == dir {
            return;
        }
        self.history.truncate(self.history_pos + 1);
        self.history.push(dir.clone());
        self.history_pos = self.history.len() - 1;
        self.current_dir = dir;
        self.context_menu = None;
        self.type_seek_buf.clear();
        save_home_state(&self.current_dir, self.view_mode, self.sort);
        self.reload();
    }

    pub fn go_back(&mut self) {
        if self.history_pos > 0 {
            self.history_pos -= 1;
            self.current_dir = self.history[self.history_pos].clone();
            self.context_menu = None;
            self.reload();
        }
    }

    pub fn go_forward(&mut self) {
        if self.history_pos + 1 < self.history.len() {
            self.history_pos += 1;
            self.current_dir = self.history[self.history_pos].clone();
            self.context_menu = None;
            self.reload();
        }
    }

    pub fn go_up(&mut self) {
        if let Some(parent) = self.current_dir.parent().map(Path::to_path_buf) {
            self.navigate(parent);
        }
    }

    pub fn reload(&mut self) {
        let epoch = self.thumb_gen.fetch_add(1, Ordering::AcqRel) + 1;
        self.thumbs.clear();
        self.posters.clear();
        self.metas.clear();
        self.entries = scan_dir(&self.current_dir, self.show_all_files);
        self.sort_and_filter();
        for entry in &self.entries {
            if !entry.is_dir && is_media_file(&entry.path) {
                let _ = self.thumb_tx.try_send(ThumbJob {
                    epoch,
                    path: entry.path.clone(),
                });
                let q = online::clean_title_query(&entry.path);
                if q.len() >= 3 {
                    let _ = self.poster_tx.try_send(PosterJob {
                        epoch,
                        path: entry.path.clone(),
                        query: q,
                    });
                }
            }
        }
    }

    pub fn drain_thumbs(&mut self) -> bool {
        let cur_epoch = self.thumb_gen.load(Ordering::Acquire);
        let mut changed = false;
        while let Ok(done) = self.thumb_rx.try_recv() {
            if done.epoch == cur_epoch {
                self.thumbs.insert(done.path.clone(), done.image);
                if done.meta.duration_label.is_some() || done.meta.res_tag.is_some() {
                    self.metas.insert(done.path, done.meta);
                }
                changed = true;
            }
        }
        while let Ok(done) = self.poster_rx.try_recv() {
            if done.epoch == cur_epoch {
                self.posters.insert(done.path, done.image);
                changed = true;
            }
        }
        changed
    }

    pub fn request_mount(&self, label: String, device: String) {
        let tx = self.mount_tx.clone();
        let _ = thread::Builder::new()
            .name("vl-mount-drive".into())
            .spawn(move || {
                let result = mount_device(&device);
                let _ = tx.try_send(MountDone { label, result });
            });
    }

    pub fn drain_mounts(&mut self) -> Vec<(String, Result<PathBuf, String>)> {
        let mut out = Vec::new();
        while let Ok(done) = self.mount_rx.try_recv() {
            if let Ok(ref mounted_path) = done.result {
                self.drives = all_drives();
                self.navigate(mounted_path.clone());
            }
            out.push((done.label, done.result));
        }
        out
    }

    pub fn thumbnail_for(&self, path: &Path) -> Option<Arc<RenderImage>> {
        self.thumbs.get(path).and_then(|o| o.clone())
    }

    pub fn poster_for(&self, path: &Path) -> Option<Arc<RenderImage>> {
        self.posters.get(path).and_then(|o| o.clone())
    }

    pub fn meta_for(&self, path: &Path) -> Option<&ThumbMeta> {
        self.metas.get(path)
    }

    pub fn toggle_sort(&mut self, field: HomeSortField) {
        self.sort.toggle(field);
        save_home_state(&self.current_dir, self.view_mode, self.sort);
        self.sort_and_filter();
    }

    pub fn set_view_mode(&mut self, mode: HomeViewMode) {
        self.view_mode = mode;
        save_home_state(&self.current_dir, self.view_mode, self.sort);
    }

    pub fn sort_and_filter(&mut self) {
        let sort = self.sort;
        self.entries.sort_by(|a, b| {
            // Folders always first.
            match (a.is_dir, b.is_dir) {
                (true, false) => return std::cmp::Ordering::Less,
                (false, true) => return std::cmp::Ordering::Greater,
                _ => {}
            }
            let ord = match sort.field {
                HomeSortField::Name => natural_cmp(&a.name, &b.name),
                HomeSortField::Size => a.size_bytes.cmp(&b.size_bytes),
                HomeSortField::Modified => a.modified.cmp(&b.modified),
            };
            if sort.ascending { ord } else { ord.reverse() }
        });

        let q = self.filter.trim().to_ascii_lowercase();
        self.filtered = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| q.is_empty() || e.name.to_ascii_lowercase().contains(&q))
            .map(|(i, _)| i)
            .collect();
        if self.selected >= self.filtered.len() {
            self.selected = self.filtered.len().saturating_sub(1);
        }
    }

    /// Windows File Explorer-style direct typing jump.
    pub fn handle_type_seek(&mut self, ch: char) -> bool {
        if ch.is_control() {
            return false;
        }
        let now = Instant::now();
        if self
            .type_seek_at
            .is_none_or(|prev| now.duration_since(prev) > Duration::from_millis(900))
        {
            self.type_seek_buf.clear();
        }
        self.type_seek_at = Some(now);
        self.type_seek_buf.push(ch.to_ascii_lowercase());

        if self.filtered.is_empty() {
            return false;
        }
        let start = (self.selected + 1) % self.filtered.len();
        let needle = self.type_seek_buf.as_str();
        for offset in 0..self.filtered.len() {
            let fi = (start + offset) % self.filtered.len();
            let e = &self.entries[self.filtered[fi]];
            if e.name.to_ascii_lowercase().starts_with(needle) {
                self.selected = fi;
                return true;
            }
        }
        false
    }

    pub fn selected_entry(&self) -> Option<&HomeEntry> {
        let idx = *self.filtered.get(self.selected)?;
        self.entries.get(idx)
    }

    /// Scrolls the active list/grid view so the selected item is visible.
    pub fn scroll_to_selected(&self) {
        let vp_h = f32::from(self.scroll_handle.bounds().size.height);
        if vp_h <= 1.0 {
            self.scroll_handle.scroll_to_item(self.selected);
            return;
        }
        let max_y = f32::from(self.scroll_handle.max_offset().y).max(0.0);
        let cur_top = (-f32::from(self.scroll_handle.offset().y)).clamp(0.0, max_y);
        let (item_top, item_h) = match self.view_mode {
            HomeViewMode::List => {
                let row_pitch = 38.0_f32;
                (8.0 + self.selected as f32 * row_pitch, 36.0_f32)
            }
            HomeViewMode::Grid => {
                let gw = (f32::from(self.scroll_handle.bounds().size.width) - 32.0).max(200.0);
                let cols = (((gw + 14.0) / 214.0).floor() as usize).max(1);
                let row = self.selected / cols;
                let row_pitch = 164.0_f32;
                (16.0 + row as f32 * row_pitch, 150.0_f32)
            }
        };
        let target_top = if item_top < cur_top {
            item_top
        } else if item_top + item_h > cur_top + vp_h {
            item_top + item_h - vp_h
        } else {
            return;
        };
        let clamped = target_top.clamp(0.0, max_y);
        self.scroll_handle.set_offset(point(px(0.0), px(-clamped)));
    }

    pub fn toggle_pin(&mut self, dir: PathBuf) {
        if let Some(pos) = self.pinned_dirs.iter().position(|p| p == &dir) {
            self.pinned_dirs.remove(pos);
        } else {
            self.pinned_dirs.push(dir);
        }
        save_pinned_dirs(&self.pinned_dirs);
    }

    pub fn can_go_back(&self) -> bool {
        self.history_pos > 0
    }

    pub fn can_go_forward(&self) -> bool {
        self.history_pos + 1 < self.history.len()
    }
}

pub fn default_home_dir() -> PathBuf {
    if let Some(home) = user_home_dir() {
        let videos = home.join("Videos");
        if videos.is_dir() {
            return videos;
        }
        return home;
    }
    PathBuf::from(".")
}

pub fn quick_places() -> Vec<(&'static str, PathBuf)> {
    let Some(home) = user_home_dir() else {
        return Vec::new();
    };
    let candidates = [
        ("Home", home.clone()),
        ("Videos", home.join("Videos")),
        ("Downloads", home.join("Downloads")),
        ("Desktop", home.join("Desktop")),
    ];
    candidates.into_iter().filter(|(_, p)| p.is_dir()).collect()
}

pub fn mounted_drives() -> Vec<(String, PathBuf)> {
    #[cfg(target_os = "windows")]
    {
        let mut out = Vec::new();
        for letter in b'A'..=b'Z' {
            let root = format!("{}:\\", letter as char);
            let p = PathBuf::from(&root);
            if p.is_dir() {
                out.push((format!("{}:", letter as char), p));
            }
        }
        out
    }
    #[cfg(target_os = "macos")]
    {
        let mut out = vec![("root".to_string(), PathBuf::from("/"))];
        if let Ok(rd) = std::fs::read_dir("/Volumes") {
            for entry in rd.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    let label = entry.file_name().to_string_lossy().into_owned();
                    out.push((label, p));
                }
            }
        }
        out
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        let mut out = vec![("root".to_string(), PathBuf::from("/"))];
        for base in ["/run/media", "/media", "/mnt"] {
            let bp = Path::new(base);
            let Ok(rd) = std::fs::read_dir(bp) else {
                continue;
            };
            for entry in rd.flatten() {
                let p = entry.path();
                if !p.is_dir() {
                    continue;
                }
                if base == "/run/media" {
                    if let Ok(sub) = std::fs::read_dir(&p) {
                        for s in sub.flatten() {
                            let sp = s.path();
                            if sp.is_dir() {
                                let label = s.file_name().to_string_lossy().into_owned();
                                out.push((label, sp));
                            }
                        }
                    }
                } else {
                    let label = entry.file_name().to_string_lossy().into_owned();
                    out.push((label, p));
                }
            }
        }
        out
    }
}

pub fn all_drives() -> Vec<DriveEntry> {
    let mut out = Vec::new();
    for (label, path) in mounted_drives() {
        out.push(DriveEntry {
            label,
            path: Some(path),
            device: None,
            size: None,
        });
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(output) = std::process::Command::new("lsblk")
            .args(["-rno", "NAME,LABEL,MOUNTPOINT,TYPE,FSTYPE,SIZE"])
            .output()
            && output.status.success()
        {
            let stdout = String::from_utf8_lossy(&output.stdout);
            for line in stdout.lines() {
                let cols: Vec<&str> = line.split(' ').collect();
                if cols.len() < 6 {
                    continue;
                }
                let name = cols[0];
                let label = cols[1];
                let mountpoint = cols[2];
                let dev_type = cols[3];
                let fstype = cols[4];
                let size = cols[5];
                if dev_type != "part" || !mountpoint.is_empty() {
                    continue;
                }
                if fstype.is_empty() || fstype == "swap" || fstype == "vfat" {
                    continue;
                }
                let display = if label.is_empty() {
                    name.to_string()
                } else {
                    label.replace("\\x20", " ")
                };
                out.push(DriveEntry {
                    label: display,
                    path: None,
                    device: Some(format!("/dev/{name}")),
                    size: Some(size.to_string()),
                });
            }
        }
    }
    out
}

pub fn mount_device(device: &str) -> Result<PathBuf, String> {
    #[cfg(target_os = "linux")]
    {
        let output = std::process::Command::new("udisksctl")
            .args(["mount", "-b", device])
            .output()
            .map_err(|e| format!("udisksctl failed: {e}"))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(if stderr.is_empty() {
                "Mount failed".to_string()
            } else {
                stderr
            });
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        // Expected: "Mounted /dev/sdX1 at /run/media/user/Label."
        if let Some((_, rest)) = stdout.split_once(" at ") {
            let p = rest.trim().trim_end_matches('.');
            if !p.is_empty() {
                return Ok(PathBuf::from(p));
            }
        }
        Err("Mounted, but could not determine mount path".to_string())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = device;
        Err("Mounting unmounted partitions is only supported on Linux.".to_string())
    }
}

pub fn breadcrumbs(dir: &Path) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    let mut cur = PathBuf::new();
    for comp in dir.components() {
        cur.push(comp);
        let label = match comp {
            std::path::Component::RootDir => "/".to_string(),
            _ => comp.as_os_str().to_string_lossy().into_owned(),
        };
        out.push((label, cur.clone()));
    }
    out
}

pub fn is_media_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|ext| {
            let lower = ext.to_ascii_lowercase();
            VIDEO_EXTS.contains(&lower.as_str())
        })
        .unwrap_or(false)
}

pub fn scan_dir(dir: &Path, show_all: bool) -> Vec<HomeEntry> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in rd.flatten() {
        let path = item.path();
        let name = item.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let Ok(meta) = item.metadata() else {
            continue;
        };
        let is_dir = meta.is_dir();
        if !is_dir && !show_all && !is_media_file(&path) {
            continue;
        }
        let size_bytes = if is_dir { 0 } else { meta.len() };
        let modified = meta.modified().ok();
        let size_label = if is_dir {
            "Folder".to_string()
        } else {
            format_size(size_bytes)
        };
        let modified_label = modified
            .map(format_modified)
            .unwrap_or_else(|| "—".to_string());
        out.push(HomeEntry {
            path,
            name,
            is_dir,
            size_bytes,
            modified,
            size_label,
            modified_label,
        });
    }
    out
}

fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.1} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

fn format_modified(ts: SystemTime) -> String {
    let secs = ts
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = secs / 86_400;
    let (y, m, d) = days_to_ymd(days as i64);
    format!("{y:04}-{m:02}-{d:02}")
}

fn days_to_ymd(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}

fn thumb_cache_dir() -> Option<PathBuf> {
    let home = user_home_dir()?;
    Some(home.join(".cache").join("veela").join("thumbnails"))
}

fn thumb_cache_key(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    let size = meta.len();
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in format!("{}|{}|{}", canon.display(), mtime, size).bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    Some(format!("{hash:016x}.vlt"))
}

fn load_cached_thumb(path: &Path) -> Option<Arc<RenderImage>> {
    let file = thumb_cache_dir()?.join(thumb_cache_key(path)?);
    let data = std::fs::read(&file).ok()?;
    if data.len() < 8 {
        return None;
    }
    let w = u32::from_le_bytes(data[0..4].try_into().ok()?);
    let h = u32::from_le_bytes(data[4..8].try_into().ok()?);
    let expected = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
    if data.len() != 8 + expected {
        return None;
    }
    let img_buf = RgbaImage::from_raw(w, h, data[8..].to_vec())?;
    Some(Arc::new(RenderImage::new(vec![Frame::new(img_buf)])))
}

fn save_cached_thumb(path: &Path, width: u32, height: u32, bgra: &[u8]) {
    let Some(dir) = thumb_cache_dir() else {
        return;
    };
    let Some(key) = thumb_cache_key(path) else {
        return;
    };
    let _ = std::fs::create_dir_all(&dir);
    let mut buf = Vec::with_capacity(8 + bgra.len());
    buf.extend_from_slice(&width.to_le_bytes());
    buf.extend_from_slice(&height.to_le_bytes());
    buf.extend_from_slice(bgra);
    let _ = std::fs::write(dir.join(key), buf);
}

fn pinned_dirs_path() -> Option<PathBuf> {
    let home = user_home_dir()?;
    Some(home.join(".config").join("veela").join("bookmarks.txt"))
}

fn load_pinned_dirs() -> Vec<PathBuf> {
    let Some(path) = pinned_dirs_path() else {
        return Vec::new();
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .collect()
}

fn save_pinned_dirs(dirs: &[PathBuf]) {
    let Some(path) = pinned_dirs_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let content = dirs
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("\n");
    let _ = std::fs::write(path, content);
}

pub fn format_duration_badge(dur_us: i64) -> String {
    let total_secs = (dur_us.max(0) / 1_000_000) as u64;
    let h = total_secs / 3600;
    let m = (total_secs % 3600) / 60;
    let s = total_secs % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

pub fn format_res_tag(width: u32, height: u32, is_hdr: bool) -> Option<String> {
    let tier = if width >= 3800 || height >= 2000 {
        "4K"
    } else if width >= 2500 || height >= 1400 {
        "1440p"
    } else if width >= 1900 || height >= 1000 {
        "1080p"
    } else if width >= 1200 || height >= 700 {
        "720p"
    } else if width > 0 || height > 0 {
        "SD"
    } else {
        return is_hdr.then(|| "HDR".to_string());
    };
    if is_hdr {
        Some(format!("{tier} HDR"))
    } else {
        Some(tier.to_string())
    }
}

fn load_cached_meta(path: &Path) -> ThumbMeta {
    let Some(dir) = thumb_cache_dir() else {
        return ThumbMeta::default();
    };
    let Some(key) = thumb_cache_key(path) else {
        return ThumbMeta::default();
    };
    let Ok(text) = std::fs::read_to_string(dir.join(format!("{key}.meta"))) else {
        return ThumbMeta::default();
    };
    let mut lines = text.lines();
    let duration_label = lines
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let res_tag = lines
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    ThumbMeta {
        duration_label,
        res_tag,
    }
}

fn save_cached_meta(path: &Path, meta: &ThumbMeta) {
    let Some(dir) = thumb_cache_dir() else {
        return;
    };
    let Some(key) = thumb_cache_key(path) else {
        return;
    };
    let _ = std::fs::create_dir_all(&dir);
    let content = format!(
        "{}\n{}",
        meta.duration_label.as_deref().unwrap_or(""),
        meta.res_tag.as_deref().unwrap_or("")
    );
    let _ = std::fs::write(dir.join(format!("{key}.meta")), content);
}

fn load_poster_image(query: &str) -> Option<Arc<RenderImage>> {
    let meta = online::fetch_metadata(query)?;
    let poster_path = meta.poster_path?;
    let img = image::open(poster_path).ok()?;
    let mut rgba = img.to_rgba8();
    // GPUI RenderImage expects BGRA pixel order on Linux/wgpu.
    for px in rgba.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new(vec![Frame::new(rgba)])))
}

fn extract_thumb_with_meta(path: &Path) -> (Option<Arc<RenderImage>>, ThumbMeta) {
    if let Some(cached) = load_cached_thumb(path) {
        let meta = load_cached_meta(path);
        if meta.duration_label.is_some() || meta.res_tag.is_some() {
            return (Some(cached), meta);
        }
        // Older cache entry without companion .meta — probe quickly for metadata only.
        if let Some(ext) = ThumbnailExtractor::open(path, 160, 4) {
            let dur = ext.duration_us().map(format_duration_badge);
            let (w, h, hdr) = ext.video_info();
            let res = format_res_tag(w, h, hdr);
            let new_meta = ThumbMeta {
                duration_label: dur,
                res_tag: res,
            };
            save_cached_meta(path, &new_meta);
            return (Some(cached), new_meta);
        }
        return (Some(cached), meta);
    }
    let Some(mut ext) = ThumbnailExtractor::open(path, 160, 90) else {
        return (None, ThumbMeta::default());
    };
    let dur_us = ext.duration_us();
    let (w, h, hdr) = ext.video_info();
    let meta = ThumbMeta {
        duration_label: dur_us.map(format_duration_badge),
        res_tag: format_res_tag(w, h, hdr),
    };
    save_cached_meta(path, &meta);
    let target_us = dur_us
        .map(|d| (d as f64 * 0.15) as i64)
        .unwrap_or(5_000_000)
        .max(1_000_000);
    let frame = ext
        .get_thumbnail(target_us)
        .or_else(|| ext.get_thumbnail(1_000_000));
    let image = frame.and_then(|frame| {
        save_cached_thumb(path, frame.width, frame.height, &frame.bgra);
        let img_buf = RgbaImage::from_raw(frame.width, frame.height, frame.bgra)?;
        Some(Arc::new(RenderImage::new(vec![Frame::new(img_buf)])))
    });
    (image, meta)
}

/// Crisp folder icon built from two layered rounded rects (tab + body).
pub fn folder_icon(color_hex: u32) -> impl IntoElement {
    let tab_color = rgb(color_hex);
    let body_color = rgb(color_hex);
    gpui::div()
        .w(px(28.0))
        .h(px(22.0))
        .flex()
        .flex_col()
        .justify_end()
        .flex_shrink_0()
        .child(
            gpui::div()
                .w(px(12.0))
                .h(px(5.0))
                .rounded_t(px(3.0))
                .bg(tab_color),
        )
        .child(
            gpui::div()
                .w(px(28.0))
                .h(px(17.0))
                .rounded_b(px(3.0))
                .rounded_tr(px(3.0))
                .bg(body_color)
                .border_t_1()
                .border_color(rgba(0xffffff33)),
        )
}

/// Renders a thumbnail or fallback media icon badge for a list row.
pub fn entry_icon(entry: &HomeEntry, thumb: Option<Arc<RenderImage>>) -> gpui::AnyElement {
    if entry.is_dir {
        folder_icon(0xe6b450).into_any_element()
    } else if let Some(ri) = thumb {
        img(ri)
            .w(px(40.0))
            .h(px(24.0))
            .rounded(px(3.0))
            .object_fit(gpui::ObjectFit::Cover)
            .flex_shrink_0()
            .into_any_element()
    } else {
        gpui::div()
            .w(px(40.0))
            .h(px(24.0))
            .rounded(px(3.0))
            .bg(rgba(0xffffff14))
            .border_1()
            .border_color(rgba(0xffffff22))
            .flex()
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .text_xs()
            .text_color(rgba(0xffffffaa))
            .child("▶")
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sort_toggle_switches_direction_and_column() {
        let mut s = HomeSort::default();
        assert_eq!(s.field, HomeSortField::Name);
        assert!(s.ascending);
        s.toggle(HomeSortField::Name);
        assert!(!s.ascending);
        s.toggle(HomeSortField::Size);
        assert_eq!(s.field, HomeSortField::Size);
        assert!(s.ascending);
    }

    #[test]
    fn type_seek_jumps_to_matching_entry() {
        let tmp = std::env::temp_dir().join(format!("vl-home-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let _ = std::fs::create_dir_all(&tmp);
        let _ = std::fs::write(tmp.join("Alpha.mp4"), b"1");
        let _ = std::fs::write(tmp.join("Beta.mkv"), b"1");
        let _ = std::fs::write(tmp.join("Gamma.mp4"), b"1");

        let mut hv = HomeViewState::new(tmp.clone());
        assert_eq!(hv.filtered.len(), 3);
        assert!(hv.handle_type_seek('b'));
        assert_eq!(hv.selected_entry().unwrap().name, "Beta.mkv");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn duration_and_res_badges_format_cleanly() {
        assert_eq!(format_duration_badge(90_000_000), "1:30");
        assert_eq!(format_duration_badge(3_725_000_000), "1:02:05");
        assert_eq!(format_res_tag(3840, 2160, true).as_deref(), Some("4K HDR"));
        assert_eq!(format_res_tag(1920, 1080, false).as_deref(), Some("1080p"));
        assert_eq!(format_res_tag(1280, 720, false).as_deref(), Some("720p"));
        assert_eq!(format_res_tag(640, 480, false).as_deref(), Some("SD"));
        assert_eq!(format_res_tag(0, 0, false), None);
    }
}
