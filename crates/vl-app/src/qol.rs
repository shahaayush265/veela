//! Pure, unit-testable Quality-of-Life helpers for `veela`.
//!
//! Covers Non-Intrusive Resume eligibility, natural-sort next-episode discovery,
//! Skip Intro/Credits chapter detection, 2-key `G`/`H` subtitle sync, and compact formatting.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use vl_core::ResumeMode;
use vl_library::is_media_extension;

/// Active non-intrusive floating Resume Pill state.
#[derive(Debug, Clone)]
pub struct ResumePrompt {
    pub position_us: i64,
    pub expires_at: Instant,
}

impl ResumePrompt {
    pub const LIFETIME: Duration = Duration::from_secs(8);

    pub fn new(position_us: i64) -> Self {
        Self {
            position_us,
            expires_at: Instant::now() + Self::LIFETIME,
        }
    }

    /// Returns `true` when `resume_us` represents meaningful mid-file progress worth offering.
    pub fn should_offer(resume_us: i64, duration_us: Option<i64>, mode: ResumeMode) -> bool {
        if mode == ResumeMode::Off || resume_us <= 5_000_000 {
            return false;
        }
        match duration_us {
            Some(dur) if dur > 0 => resume_us < (dur * 96 / 100),
            _ => true,
        }
    }
}

/// Active undo-seek toast entry (`Ctrl+Z` restores the previous playback position).
#[derive(Debug, Clone)]
pub struct UndoSeek {
    pub prev_pos_us: i64,
    pub expires_at: Instant,
}

impl UndoSeek {
    pub const LIFETIME: Duration = Duration::from_secs(4);
    pub const MIN_JUMP_US: i64 = 5_000_000;

    pub fn new(prev_pos_us: i64) -> Self {
        Self {
            prev_pos_us: prev_pos_us.max(0),
            expires_at: Instant::now() + Self::LIFETIME,
        }
    }
}

/// 2-key VLC-killer subtitle sync state: press `G` when you hear dialogue, `H` when you see the line.
#[derive(Debug, Default, Clone, Copy)]
pub struct SubtitleSyncTap {
    heard_us: Option<i64>,
    seen_us: Option<i64>,
}

impl SubtitleSyncTap {
    /// Marks the playback timestamp where dialogue was heard; returns computed delay delta (ms) if `H` was tapped.
    pub fn mark_heard(&mut self, pos_us: i64) -> Option<i64> {
        self.heard_us = Some(pos_us);
        self.try_compute_delta_ms()
    }

    /// Marks the playback timestamp where the subtitle appeared; returns computed delay delta (ms) if `G` was tapped.
    pub fn mark_seen(&mut self, pos_us: i64) -> Option<i64> {
        self.seen_us = Some(pos_us);
        self.try_compute_delta_ms()
    }

    fn try_compute_delta_ms(&mut self) -> Option<i64> {
        let (heard, seen) = (self.heard_us?, self.seen_us?);
        self.heard_us = None;
        self.seen_us = None;
        // Positive subtitle delay shifts text later; if heard at 12s and seen at 10s, delay += 2000 ms.
        let delta_ms = ((heard - seen) / 1_000).clamp(-30_000, 30_000);
        Some(delta_ms)
    }
}

/// Returns a floating pill label (e.g. `"Skip Intro"` / `"Skip Credits"`) if a chapter title matches.
pub fn skippable_chapter_label(title: &str) -> Option<&'static str> {
    let lower = title.to_ascii_lowercase();
    for word in lower.split(|c: char| !c.is_ascii_alphanumeric()) {
        match word {
            "opening" | "intro" | "op" => return Some("Skip Intro"),
            "recap" => return Some("Skip Recap"),
            "ending" | "outro" | "ed" | "credits" => return Some("Skip Credits"),
            _ => {}
        }
    }
    None
}

/// Natural-sort compares strings so `Ep2.mkv` precedes `Ep10.mkv`.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut ai = a.bytes().peekable();
    let mut bi = b.bytes().peekable();
    while let (Some(&ac), Some(&bc)) = (ai.peek(), bi.peek()) {
        if ac.is_ascii_digit() && bc.is_ascii_digit() {
            let mut an = 0_u128;
            let mut ad = 0_usize;
            while let Some(&d) = ai.peek() {
                if !d.is_ascii_digit() {
                    break;
                }
                an = an.saturating_mul(10).saturating_add(u128::from(d - b'0'));
                ad += 1;
                ai.next();
            }
            let mut bn = 0_u128;
            let mut bd = 0_usize;
            while let Some(&d) = bi.peek() {
                if !d.is_ascii_digit() {
                    break;
                }
                bn = bn.saturating_mul(10).saturating_add(u128::from(d - b'0'));
                bd += 1;
                bi.next();
            }
            match an.cmp(&bn).then_with(|| ad.cmp(&bd)) {
                Ordering::Equal => continue,
                ord => return ord,
            }
        }
        let al = ac.to_ascii_lowercase();
        let bl = bc.to_ascii_lowercase();
        match al.cmp(&bl) {
            Ordering::Equal => {
                ai.next();
                bi.next();
            }
            ord => return ord,
        }
    }
    ai.count().cmp(&bi.count())
}

/// Parsed series + season + episode identity extracted from a media filename.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpisodeInfo {
    pub series: String,
    pub season: Option<u32>,
    pub episode: u32,
}

fn strip_noise_tags(s: &str) -> String {
    // Drop bracketed/parenthesized tags like `[SubsPlease]`, `(1080p)`, `(2024)` for series matching.
    let mut out = String::with_capacity(s.len());
    let mut depth_sq = 0_usize;
    let mut depth_pr = 0_usize;
    for ch in s.chars() {
        match ch {
            '[' => depth_sq += 1,
            ']' => depth_sq = depth_sq.saturating_sub(1),
            '(' => depth_pr += 1,
            ')' => depth_pr = depth_pr.saturating_sub(1),
            _ if depth_sq == 0 && depth_pr == 0 => out.push(ch),
            _ => {}
        }
    }
    out
}

fn normalize_series(raw: &str) -> String {
    let cleaned = strip_noise_tags(raw);
    let mut tokens: Vec<String> = Vec::new();
    for tok in cleaned
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
    {
        let low = tok.to_ascii_lowercase();
        if matches!(
            low.as_str(),
            "1080p"
                | "2160p"
                | "720p"
                | "480p"
                | "4k"
                | "uhd"
                | "hdr"
                | "hdr10"
                | "dv"
                | "web"
                | "webrip"
                | "webdl"
                | "bluray"
                | "bdrip"
                | "brrip"
                | "hdtv"
                | "x264"
                | "x265"
                | "h264"
                | "h265"
                | "hevc"
                | "av1"
                | "aac"
                | "ac3"
                | "eac3"
                | "dts"
                | "flac"
                | "remux"
                | "repack"
                | "proper"
                | "dual"
                | "multi"
        ) {
            break;
        }
        tokens.push(low);
    }
    tokens.join(" ")
}

fn parse_digits_prefix(bytes: &[u8]) -> Option<(u32, usize)> {
    let mut i = 0_usize;
    let mut val = 0_u32;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        val = val
            .saturating_mul(10)
            .saturating_add(u32::from(bytes[i] - b'0'));
        i += 1;
    }
    (i > 0 && i <= 4).then_some((val, i))
}

/// Extracts season/episode numbers and normalized series prefix from common TV & anime naming schemes.
pub fn parse_episode_info(filename: &str) -> Option<EpisodeInfo> {
    let stem = Path::new(filename)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(filename);
    let cleaned = strip_noise_tags(stem);
    let b = cleaned.as_bytes();
    let len = b.len();

    // 1. S01E02, S1.E02, S01 E02, S01E02-E03
    for i in 0..len {
        let prev_ok = i == 0 || !b[i - 1].is_ascii_alphanumeric();
        if prev_ok
            && matches!(b[i], b's' | b'S')
            && let Some((season, s_len)) = parse_digits_prefix(&b[i + 1..])
        {
            let mut j = i + 1 + s_len;
            while j < len && matches!(b[j], b'.' | b'_' | b' ' | b'-') {
                j += 1;
            }
            if j < len
                && matches!(b[j], b'e' | b'E')
                && let Some((ep, e_len)) = parse_digits_prefix(&b[j + 1..])
            {
                let end = j + 1 + e_len;
                let next_ok = end >= len || !b[end].is_ascii_alphanumeric() || b[end] == b'v';
                if next_ok && season > 0 && ep > 0 {
                    let series = normalize_series(&cleaned[..i]);
                    if !series.is_empty() {
                        return Some(EpisodeInfo {
                            series,
                            season: Some(season),
                            episode: ep,
                        });
                    }
                }
            }
        }
    }

    // 2. 1x02 / 02x14
    for i in 0..len {
        let prev_ok = i == 0 || !b[i - 1].is_ascii_alphanumeric();
        if prev_ok
            && b[i].is_ascii_digit()
            && let Some((season, s_len)) = parse_digits_prefix(&b[i..])
        {
            let j = i + s_len;
            if j < len
                && matches!(b[j], b'x' | b'X')
                && let Some((ep, e_len)) = parse_digits_prefix(&b[j + 1..])
            {
                let end = j + 1 + e_len;
                let next_ok = end >= len || !b[end].is_ascii_alphanumeric();
                if next_ok && (1..=30).contains(&season) && (1..=500).contains(&ep) {
                    let series = normalize_series(&cleaned[..i]);
                    if !series.is_empty() {
                        return Some(EpisodeInfo {
                            series,
                            season: Some(season),
                            episode: ep,
                        });
                    }
                }
            }
        }
    }

    // 3. Episode 02 / Ep 02 / Ep.02 / Ep02 / E02 / Part 02 / Pt 02
    let lower = cleaned.to_ascii_lowercase();
    let lb = lower.as_bytes();
    for kw in ["episode", "part", "ep", "pt", "e"] {
        let klen = kw.len();
        let mut i = 0_usize;
        while i + klen <= len {
            let prev_ok = i == 0 || !lb[i - 1].is_ascii_alphanumeric();
            if prev_ok && &lb[i..i + klen] == kw.as_bytes() {
                let mut j = i + klen;
                while j < len && matches!(lb[j], b'.' | b'_' | b' ' | b'-') {
                    j += 1;
                }
                if let Some((ep, e_len)) = parse_digits_prefix(&lb[j..]) {
                    let end = j + e_len;
                    let next_ok = end >= len || !lb[end].is_ascii_alphanumeric() || lb[end] == b'v';
                    let has_sep_or_short = j > i + klen || kw != "e" || e_len >= 2;
                    if next_ok && has_sep_or_short && (1..=2000).contains(&ep) {
                        let series = normalize_series(&cleaned[..i]);
                        if !series.is_empty() {
                            return Some(EpisodeInfo {
                                series,
                                season: None,
                                episode: ep,
                            });
                        }
                    }
                }
            }
            i += 1;
        }
    }

    // 4. Anime style: `Show Name - 02` or `Show Name - 02v2`
    if let Some(dash_idx) = cleaned.rfind(" - ") {
        let after = cleaned[dash_idx + 3..].trim_start();
        if let Some((ep, e_len)) = parse_digits_prefix(after.as_bytes()) {
            let rest = &after[e_len..];
            let next_ok = rest.is_empty()
                || rest.starts_with(' ')
                || rest.starts_with('.')
                || rest.starts_with('v')
                || rest.starts_with('V');
            if next_ok && (1..=2000).contains(&ep) {
                let series = normalize_series(&cleaned[..dash_idx]);
                if !series.is_empty() {
                    return Some(EpisodeInfo {
                        series,
                        season: None,
                        episode: ep,
                    });
                }
            }
        }
    }

    None
}

fn is_bonus_or_sample(filename: &str) -> bool {
    let low = filename.to_ascii_lowercase();
    low.split(|c: char| !c.is_ascii_alphanumeric()).any(|tok| {
        matches!(
            tok,
            "sample" | "trailer" | "teaser" | "preview" | "ncop" | "nced" | "creditless"
        )
    })
}

fn series_matches(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let at: Vec<&str> = a.split_whitespace().collect();
    let bt: Vec<&str> = b.split_whitespace().collect();
    if at.is_empty() || bt.is_empty() {
        return false;
    }
    let common = at.iter().filter(|t| bt.contains(t)).count();
    let denom = at.len().max(bt.len());
    (common as f32 / denom as f32) >= 0.75
}

fn stem_skeleton(filename: &str) -> String {
    let stem = Path::new(filename)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(filename);
    let mut out = String::with_capacity(stem.len());
    let mut in_digit = false;
    for ch in stem.chars() {
        if ch.is_ascii_digit() {
            if !in_digit {
                out.push('#');
                in_digit = true;
            }
        } else {
            in_digit = false;
            out.push(ch.to_ascii_lowercase());
        }
    }
    out
}

fn parse_season_dir_number(name: &str) -> Option<u32> {
    let low = name.to_ascii_lowercase();
    let trimmed = low.trim();
    if let Some(rest) = trimmed.strip_prefix("season") {
        let rest = rest.trim_start_matches([' ', '.', '_', '-']);
        return parse_digits_prefix(rest.as_bytes()).map(|(n, _)| n);
    }
    if let Some(rest) = trimmed.strip_prefix('s')
        && let Some((n, consumed)) = parse_digits_prefix(rest.as_bytes())
        && consumed == rest.len()
        && (1..=99).contains(&n)
    {
        return Some(n);
    }
    None
}

/// Discovers upcoming episodes in the same folder (and subsequent season folders when organized
/// as `Season 1/`, `Season 2/`), filtering out samples/trailers and unrelated files.
pub fn discover_next_episodes(current: &Path, max_items: usize) -> Vec<PathBuf> {
    if max_items == 0 {
        return Vec::new();
    }
    let Some(parent) = current.parent() else {
        return Vec::new();
    };
    let Some(cur_name_os) = current.file_name() else {
        return Vec::new();
    };
    let cur_name = cur_name_os.to_string_lossy();
    let cur_is_bonus = is_bonus_or_sample(&cur_name);

    let mut dirs_to_scan: Vec<(PathBuf, Option<u32>)> = vec![(parent.to_path_buf(), None)];
    let cur_dir_season = parent
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(parse_season_dir_number);
    let cur_info = parse_episode_info(&cur_name);

    if let (Some(cur_s), Some(grandparent)) = (cur_dir_season, parent.parent())
        && let Ok(rd) = std::fs::read_dir(grandparent)
    {
        let mut next_season_dirs: Vec<(u32, PathBuf)> = rd
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                if !p.is_dir() {
                    return None;
                }
                let s = p.file_name()?.to_str().and_then(parse_season_dir_number)?;
                (s > cur_s).then_some((s, p))
            })
            .collect();
        next_season_dirs.sort_by_key(|(s, _)| *s);
        for (s, p) in next_season_dirs {
            dirs_to_scan.push((p, Some(s)));
        }
    }

    if let Some(ref cur_ep) = cur_info {
        let cur_key = (
            cur_ep.season.or(cur_dir_season).unwrap_or(1),
            cur_ep.episode,
        );
        let mut matches: Vec<((u32, u32), PathBuf)> = Vec::new();
        for (dir, dir_season_override) in dirs_to_scan {
            let Ok(rd) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in rd.flatten() {
                let path = entry.path();
                if !path.is_file() || !is_media_extension(&path) {
                    continue;
                }
                let Some(fname) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
                    continue;
                };
                if path == current || (!cur_is_bonus && is_bonus_or_sample(&fname)) {
                    continue;
                }
                let Some(ep) = parse_episode_info(&fname) else {
                    continue;
                };
                if !series_matches(&cur_ep.series, &ep.series) {
                    continue;
                }
                let season = ep
                    .season
                    .or(dir_season_override)
                    .or(cur_dir_season)
                    .unwrap_or(1);
                let key = (season, ep.episode);
                if key > cur_key {
                    matches.push((key, path));
                }
            }
        }
        matches.sort_by(|(ka, pa), (kb, pb)| {
            ka.cmp(kb).then_with(|| {
                let an = pa.file_name().and_then(|n| n.to_str()).unwrap_or_default();
                let bn = pb.file_name().and_then(|n| n.to_str()).unwrap_or_default();
                natural_cmp(an, bn)
            })
        });
        return matches
            .into_iter()
            .take(max_items)
            .map(|(_, p)| p)
            .collect();
    }

    // Fallback for generic numbered files (`lecture_01.mp4`, `part_2.mkv`): require identical stem skeleton
    // so unrelated videos in the same directory are never auto-queued.
    let cur_skel = stem_skeleton(&cur_name);
    let has_num = cur_skel.contains('#');
    if !has_num {
        return Vec::new();
    }
    let mut entries: Vec<PathBuf> = std::fs::read_dir(parent)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            if !p.is_file() || !is_media_extension(p) || p == current {
                return false;
            }
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if !cur_is_bonus && is_bonus_or_sample(&name) {
                return false;
            }
            stem_skeleton(&name) == cur_skel && natural_cmp(&name, &cur_name) == Ordering::Greater
        })
        .collect();
    entries.sort_by(|a, b| {
        let an = a.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let bn = b.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        natural_cmp(an, bn)
    });
    entries.truncate(max_items);
    entries
}

/// Formats byte counts cleanly for live recording badges (`812 KB`, `42.3 MB`, `1.4 GB`).
pub fn format_bytes_compact(bytes: u64) -> String {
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

#[cfg(test)]
mod tests {
    use super::{
        EpisodeInfo, ResumePrompt, SubtitleSyncTap, discover_next_episodes, format_bytes_compact,
        natural_cmp, parse_episode_info, skippable_chapter_label,
    };
    use std::cmp::Ordering;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};
    use vl_core::ResumeMode;

    #[test]
    fn resume_eligibility_respects_thresholds_and_mode() {
        assert!(!ResumePrompt::should_offer(
            3_000_000,
            Some(100_000_000),
            ResumeMode::Ask
        ));
        assert!(ResumePrompt::should_offer(
            30_000_000,
            Some(100_000_000),
            ResumeMode::Ask
        ));
        assert!(!ResumePrompt::should_offer(
            97_000_000,
            Some(100_000_000),
            ResumeMode::Ask
        ));
        assert!(!ResumePrompt::should_offer(
            30_000_000,
            Some(100_000_000),
            ResumeMode::Off
        ));
        assert!(ResumePrompt::should_offer(
            30_000_000,
            None,
            ResumeMode::Auto
        ));
    }

    #[test]
    fn natural_sort_and_chapter_skip_and_gh_sync_work() {
        assert_eq!(natural_cmp("Ep2.mkv", "Ep10.mkv"), Ordering::Less);
        assert_eq!(
            natural_cmp("show_s01e01.mkv", "show_S01E02.mkv"),
            Ordering::Less
        );
        assert_eq!(skippable_chapter_label("Opening Theme"), Some("Skip Intro"));
        assert_eq!(skippable_chapter_label("OP"), Some("Skip Intro"));
        assert_eq!(skippable_chapter_label("End Credits"), Some("Skip Credits"));
        assert_eq!(skippable_chapter_label("Act II"), None);

        let mut tap = SubtitleSyncTap::default();
        assert_eq!(tap.mark_heard(12_000_000), None);
        assert_eq!(tap.mark_seen(10_500_000), Some(1_500));
        assert_eq!(format_bytes_compact(512), "512 B");
        assert_eq!(format_bytes_compact(2048), "2 KB");
        assert_eq!(format_bytes_compact(5 * 1024 * 1024), "5.0 MB");
    }

    #[test]
    fn episode_parser_and_next_episode_discovery_work() {
        assert_eq!(
            parse_episode_info("My.Show.S01E02.1080p.WEB.x264.mkv"),
            Some(EpisodeInfo {
                series: "my show".into(),
                season: Some(1),
                episode: 2,
            })
        );
        assert_eq!(
            parse_episode_info("Show Name 1x05.mp4"),
            Some(EpisodeInfo {
                series: "show name".into(),
                season: Some(1),
                episode: 5,
            })
        );
        assert_eq!(
            parse_episode_info("[SubsPlease] Great Anime - 09 (1080p).mkv"),
            Some(EpisodeInfo {
                series: "great anime".into(),
                season: None,
                episode: 9,
            })
        );

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("vl_ep_test_{stamp}"));
        let s1 = root.join("Season 1");
        let s2 = root.join("Season 2");
        fs::create_dir_all(&s1).unwrap();
        fs::create_dir_all(&s2).unwrap();

        let files = [
            s1.join("My.Show.S01E01.mkv"),
            s1.join("My.Show.S01E02.mkv"),
            s1.join("My.Show.S01E10.mkv"),
            s1.join("My.Show.S01E03.sample.mkv"),
            s1.join("Unrelated.Movie.2024.mkv"),
            s2.join("My.Show.S02E01.mkv"),
        ];
        for f in &files {
            fs::write(f, b"").unwrap();
        }
        let next = discover_next_episodes(&files[0], 10);
        let names: Vec<String> = next
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            vec![
                "My.Show.S01E02.mkv",
                "My.Show.S01E10.mkv",
                "My.Show.S02E01.mkv"
            ]
        );

        let _ = fs::remove_dir_all(&root);
    }
}
