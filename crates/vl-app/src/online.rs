//! Online subtitle search/download and media metadata/poster lookup helpers.
//!
//! Uses system `curl` with strict timeouts and argument arrays (zero shell
//! invocation) plus `serde_json` so zero extra Rust HTTP dependencies are needed.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone)]
pub struct SubtitleHit {
    pub title: String,
    pub language: String,
    pub source: String,
    pub download_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaMetadata {
    pub title: String,
    pub year: Option<String>,
    pub rating: Option<String>,
    pub plot: Option<String>,
    pub poster_path: Option<PathBuf>,
    #[serde(default)]
    pub episode_code: Option<String>,
    #[serde(default)]
    pub episode_title: Option<String>,
    #[serde(default)]
    pub episode_plot: Option<String>,
    #[serde(default)]
    pub cast: Vec<String>,
    #[serde(default)]
    pub directors: Vec<String>,
    #[serde(default)]
    pub writers: Vec<String>,
    #[serde(default)]
    pub producers: Vec<String>,
}

/// Maps ISO 639-1 / 639-2 (B/T) and BCP-47 language tags (e.g. `en-US`, `zh-Hans`, `eng`)
/// to human-readable language names.
pub fn language_name(code: &str) -> String {
    let trimmed = code.trim();
    if trimmed.is_empty() {
        return "Unknown".to_string();
    }
    let lower = trimmed.to_ascii_lowercase();
    let base = lower.split(['-', '_']).next().unwrap_or(&lower);
    let name = match base {
        "en" | "eng" => "English",
        "hi" | "hin" => "Hindi",
        "ja" | "jpn" => "Japanese",
        "ko" | "kor" => "Korean",
        "es" | "spa" => "Spanish",
        "fr" | "fra" | "fre" => "French",
        "de" | "deu" | "ger" => "German",
        "it" | "ita" => "Italian",
        "pt" | "por" => {
            return if lower.contains("br") {
                "Portuguese (Brazil)".to_string()
            } else {
                "Portuguese".to_string()
            };
        }
        "ru" | "rus" => "Russian",
        "zh" | "zho" | "chi" => {
            return if lower.contains("hant") || lower.contains("tw") || lower.contains("hk") {
                "Chinese (Traditional)".to_string()
            } else if lower.contains("hans") || lower.contains("cn") {
                "Chinese (Simplified)".to_string()
            } else {
                "Chinese".to_string()
            };
        }
        "ar" | "ara" => "Arabic",
        "ta" | "tam" => "Tamil",
        "te" | "tel" => "Telugu",
        "ml" | "mal" => "Malayalam",
        "kn" | "kan" => "Kannada",
        "bn" | "ben" => "Bengali",
        "mr" | "mar" => "Marathi",
        "gu" | "guj" => "Gujarati",
        "pa" | "pan" => "Punjabi",
        "ur" | "urd" => "Urdu",
        "tr" | "tur" => "Turkish",
        "nl" | "nld" | "dut" => "Dutch",
        "pl" | "pol" => "Polish",
        "sv" | "swe" => "Swedish",
        "no" | "nob" | "nno" | "nor" => "Norwegian",
        "da" | "dan" => "Danish",
        "fi" | "fin" => "Finnish",
        "cs" | "ces" | "cze" => "Czech",
        "sk" | "slk" | "slo" => "Slovak",
        "hu" | "hun" => "Hungarian",
        "ro" | "ron" | "rum" => "Romanian",
        "bg" | "bul" => "Bulgarian",
        "uk" | "ukr" => "Ukrainian",
        "el" | "ell" | "gre" => "Greek",
        "he" | "heb" => "Hebrew",
        "fa" | "fas" | "per" => "Persian",
        "th" | "tha" => "Thai",
        "vi" | "vie" => "Vietnamese",
        "id" | "ind" => "Indonesian",
        "ms" | "msa" | "may" => "Malay",
        "tl" | "tgl" | "fil" => "Filipino",
        "ca" | "cat" => "Catalan",
        "hr" | "hrv" => "Croatian",
        "sr" | "srp" => "Serbian",
        "sl" | "slv" => "Slovenian",
        "und" | "unk" | "unknown" => "Unknown",
        _ => return trimmed.to_string(),
    };
    name.to_string()
}

/// Parses `(season, episode)` robustly from filenames such as:
/// `S01E02`, `S01.E02`, `s1 e2`, `1x02`, `Season 2 Episode 5`, `Ep 09`, or `- 09`.
pub fn parse_season_episode(path: &Path) -> Option<(u32, u32)> {
    let stem = path.file_stem()?.to_str()?;
    let lower = stem.to_ascii_lowercase();
    let tokens: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect();

    // 1. Combined token: S01E02 / s1e2 / 1x02 / 02x10
    for tok in &tokens {
        if let Some(rest) = tok.strip_prefix('s')
            && let Some(e_pos) = rest.find('e')
            && e_pos > 0
            && e_pos + 1 < rest.len()
        {
            let s_str = &rest[..e_pos];
            let e_str = &rest[e_pos + 1..];
            if s_str.bytes().all(|b| b.is_ascii_digit())
                && e_str.bytes().all(|b| b.is_ascii_digit())
                && let (Ok(s), Ok(e)) = (s_str.parse::<u32>(), e_str.parse::<u32>())
            {
                return Some((s, e));
            }
        }
        if let Some(x_pos) = tok.find('x')
            && x_pos > 0
            && x_pos + 1 < tok.len()
        {
            let s_str = &tok[..x_pos];
            let e_str = &tok[x_pos + 1..];
            if s_str.len() <= 2
                && e_str.len() <= 3
                && s_str.bytes().all(|b| b.is_ascii_digit())
                && e_str.bytes().all(|b| b.is_ascii_digit())
                && let (Ok(s), Ok(e)) = (s_str.parse::<u32>(), e_str.parse::<u32>())
            {
                return Some((s, e));
            }
        }
    }

    // 2. Separate tokens: "Season 1 Episode 5", "S01 E02", "S1 Ep 03"
    let mut season: Option<u32> = None;
    let mut episode: Option<u32> = None;
    for pair in tokens.windows(2) {
        let (k, v) = (pair[0], pair[1]);
        if matches!(k, "season" | "s")
            && v.bytes().all(|b| b.is_ascii_digit())
            && v.len() <= 2
            && let Ok(n) = v.parse::<u32>()
        {
            season = Some(n);
        } else if matches!(k, "episode" | "ep" | "e")
            && v.bytes().all(|b| b.is_ascii_digit())
            && v.len() <= 3
            && let Ok(n) = v.parse::<u32>()
        {
            episode = Some(n);
        }
    }
    if let (Some(s), Some(e)) = (season, episode) {
        return Some((s, e));
    }
    if let Some(e) = episode {
        return Some((1, e));
    }

    // 3. Standalone prefix tokens: "S01" + "E02" separated by punctuation
    for tok in &tokens {
        if let Some(rest) = tok.strip_prefix('s')
            && !rest.is_empty()
            && rest.len() <= 2
            && rest.bytes().all(|b| b.is_ascii_digit())
            && let Ok(n) = rest.parse::<u32>()
        {
            season = Some(n);
        } else if let Some(rest) = tok.strip_prefix("ep").or_else(|| tok.strip_prefix('e'))
            && !rest.is_empty()
            && rest.len() <= 3
            && rest.bytes().all(|b| b.is_ascii_digit())
            && let Ok(n) = rest.parse::<u32>()
        {
            episode = Some(n);
        }
    }
    if let (Some(s), Some(e)) = (season, episode) {
        return Some((s, e));
    }

    // 4. Anime-style " - 09 " episode number
    if let Some((_, after_dash)) = lower.split_once(" - ")
        && let Some(first_tok) = after_dash.split_whitespace().next()
        && first_tok.bytes().all(|b| b.is_ascii_digit())
        && !first_tok.is_empty()
        && first_tok.len() <= 3
        && let Ok(n) = first_tok.parse::<u32>()
    {
        return Some((1, n));
    }

    None
}

/// Cleans a media filename into a search query (strips extension, dots, release tags).
pub fn clean_title_query(path: &Path) -> String {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let replaced = stem.replace(['.', '_'], " ");
    let mut parts = Vec::new();
    let mut in_bracket = false;
    for raw_tok in replaced.split_whitespace() {
        // Strip bracketed release tags like `[Hindi DDP 5.1 ...]` once they start.
        if raw_tok.starts_with('[') {
            if !raw_tok.ends_with(']') {
                in_bracket = true;
            }
            if !parts.is_empty() {
                break;
            }
            continue;
        }
        if in_bracket {
            if raw_tok.ends_with(']') {
                in_bracket = false;
            }
            continue;
        }
        // Unwrap parenthesized tokens: keep 4-digit year `(2026)` as `2026`, stop at other tags
        // once we already have title words (e.g. `(PSA-UHDMovies)`).
        let tok = if let Some(inner) = raw_tok.strip_prefix('(').and_then(|s| s.strip_suffix(')')) {
            if is_year_token(inner) {
                inner
            } else if !parts.is_empty() {
                break;
            } else {
                inner
            }
        } else {
            raw_tok.trim_matches(['(', ')', '[', ']'])
        };
        if tok.is_empty() || tok == "-" {
            continue;
        }
        let lower = tok.to_ascii_lowercase();
        let first_seg = lower.split('-').next().unwrap_or(&lower);
        if is_episode_token(&lower)
            || is_release_stop_word(&lower)
            || (first_seg != lower && is_release_stop_word(first_seg))
        {
            if !parts.is_empty() {
                break;
            }
            continue;
        }
        parts.push(tok);
    }
    if parts.is_empty() {
        replaced.trim().to_string()
    } else {
        parts.join(" ")
    }
}

fn is_year_token(s: &str) -> bool {
    s.len() == 4
        && s.bytes().all(|b| b.is_ascii_digit())
        && matches!(s.parse::<u32>(), Ok(1900..=2099))
}

fn is_release_stop_word(lower: &str) -> bool {
    matches!(
        lower,
        "1080p"
            | "2160p"
            | "720p"
            | "480p"
            | "360p"
            | "4k"
            | "8k"
            | "hdr"
            | "hdr10"
            | "hdr10plus"
            | "sdr"
            | "dv"
            | "dovi"
            | "imax"
            | "10bit"
            | "8bit"
            | "web"
            | "web-dl"
            | "web-rip"
            | "webrip"
            | "webdl"
            | "bluray"
            | "blu-ray"
            | "bdrip"
            | "bd-rip"
            | "brrip"
            | "hdrip"
            | "hd-rip"
            | "dvdrip"
            | "dvdscr"
            | "hdcam"
            | "hdts"
            | "hdtv"
            | "pdtv"
            | "remux"
            | "remastered"
            | "uhd"
            | "proper"
            | "repack"
            | "extended"
            | "unrated"
            | "theatrical"
            | "criterion"
            | "uncut"
            | "x264"
            | "x265"
            | "h264"
            | "h265"
            | "hevc"
            | "av1"
            | "xvid"
            | "divx"
            | "aac"
            | "dd"
            | "dd5"
            | "ddp"
            | "ddp5"
            | "ac3"
            | "eac3"
            | "atmos"
            | "truehd"
            | "dts"
            | "dtshd"
            | "flac"
            | "opus"
            | "esub"
            | "esubs"
            | "complete"
            | "season"
            | "hindi"
            | "english"
            | "tamil"
            | "telugu"
            | "malayalam"
            | "kannada"
            | "bengali"
            | "marathi"
            | "punjabi"
            | "dual"
            | "multi"
            | "audio"
            | "dubbed"
            | "subbed"
            | "amzn"
            | "dsnp"
            | "atvp"
            | "hmax"
            | "hulu"
            | "pcok"
            | "yify"
            | "yts"
            | "rarbg"
            | "uhdmovies"
            | "vegamovies"
            | "1vegamovies"
            | "psa"
    )
}

/// Splits a cleaned query into `(title_without_year, Option<year>)` when it ends
/// with a trailing 4-digit year (e.g. `"The Odyssey 2026"` -> `("The Odyssey", Some("2026"))`).
fn split_title_and_year(query: &str) -> (String, Option<String>) {
    let tokens: Vec<&str> = query.split_whitespace().collect();
    if tokens.len() >= 2
        && let Some(last) = tokens.last()
        && is_year_token(last)
    {
        let title = tokens[..tokens.len() - 1].join(" ");
        return (title, Some((*last).to_string()));
    }
    (query.to_string(), None)
}

fn is_episode_token(lower: &str) -> bool {
    let bytes = lower.as_bytes();
    // Matches s01e02, s01, e01, ep01, 1x02
    if let Some(rest) = lower.strip_prefix('s')
        && rest.len() >= 2
        && rest.as_bytes()[0].is_ascii_digit()
        && rest.as_bytes()[1].is_ascii_digit()
    {
        return true;
    }
    if let Some(rest) = lower.strip_prefix("ep")
        && !rest.is_empty()
        && rest.bytes().all(|b| b.is_ascii_digit())
    {
        return true;
    }
    if let Some(rest) = lower.strip_prefix('e')
        && rest.len() >= 2
        && rest.bytes().all(|b| b.is_ascii_digit())
    {
        return true;
    }
    if bytes.len() >= 4
        && let Some(x) = lower.find('x')
        && x > 0
        && x + 1 < bytes.len()
        && lower[..x].bytes().all(|b| b.is_ascii_digit())
        && lower[x + 1..].bytes().all(|b| b.is_ascii_digit())
    {
        return true;
    }
    false
}

fn cache_hash(key: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in key.bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

fn user_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

/// Returns the local poster cache path for a cleaned query key.
pub fn poster_cache_path(key: &str) -> Option<PathBuf> {
    let home = user_home_dir()?;
    Some(
        home.join(".cache")
            .join("veela")
            .join("posters")
            .join(format!("{}.jpg", cache_hash(key))),
    )
}

fn metadata_cache_path(key: &str) -> Option<PathBuf> {
    let home = user_home_dir()?;
    Some(
        home.join(".cache")
            .join("veela")
            .join("posters")
            .join(format!("{}.json", cache_hash(key))),
    )
}

fn miss_cache_path(key: &str) -> Option<PathBuf> {
    let home = user_home_dir()?;
    Some(
        home.join(".cache")
            .join("veela")
            .join("posters")
            .join(format!("{}.miss", cache_hash(key))),
    )
}

fn is_negative_cached(key: &str) -> bool {
    const MISS_TTL_SECS: u64 = 24 * 3600;
    let Some(path) = miss_cache_path(key) else {
        return false;
    };
    let Ok(meta) = std::fs::metadata(&path) else {
        return false;
    };
    let Ok(modified) = meta.modified() else {
        return false;
    };
    modified
        .elapsed()
        .map(|d| d.as_secs() < MISS_TTL_SECS)
        .unwrap_or(false)
}

fn mark_negative_cached(key: &str) {
    let Some(path) = miss_cache_path(key) else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, b"");
}

fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else if b == b' ' {
            out.push('+');
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(windows)]
fn configure_no_window(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn configure_no_window(_cmd: &mut Command) {}

fn curl_get(url: &str, extra_headers: &[(&str, &str)]) -> Result<String, String> {
    let mut cmd = Command::new("curl");
    configure_no_window(&mut cmd);
    cmd.args(["-sSL", "--max-time", "3", "--fail"]);
    for (k, v) in extra_headers {
        cmd.arg("-H").arg(format!("{k}: {v}"));
    }
    cmd.arg(url);
    let out = cmd.output().map_err(|e| format!("curl failed: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() {
            format!("HTTP request failed ({})", out.status)
        } else {
            err
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn curl_download(url: &str, dest: &Path) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut cmd = Command::new("curl");
    configure_no_window(&mut cmd);
    let out = cmd
        .args(["-sSL", "--max-time", "5", "--fail", "-o"])
        .arg(dest)
        .arg(url)
        .output()
        .map_err(|e| format!("curl download failed: {e}"))?;
    if !out.status.success() {
        return Err(format!("Download failed ({})", out.status));
    }
    Ok(())
}

/// Fetches metadata + poster art using local cache first, then free public APIs
/// (IMDb suggestion + Wikipedia/Wikidata for movies, TVMaze for shows + episode synopsis + cast,
/// iTunes Search as fallback).
pub fn fetch_metadata(query: &str) -> Option<MediaMetadata> {
    fetch_metadata_for_episode(query, None)
}

/// Fetches metadata including optional `(season, episode)` synopsis and top cast.
pub fn fetch_metadata_for_episode(
    query: &str,
    episode: Option<(u32, u32)>,
) -> Option<MediaMetadata> {
    let key = query.trim();
    if key.is_empty() {
        return None;
    }
    let cache_key = match episode {
        Some((s, e)) => format!("v2::{key}__s{s:02}e{e:02}"),
        None => format!("v2::{key}"),
    };
    if let Some(meta_path) = metadata_cache_path(&cache_key)
        && let Ok(text) = std::fs::read_to_string(&meta_path)
        && let Ok(cached) = serde_json::from_str::<MediaMetadata>(&text)
    {
        return Some(cached);
    }
    if is_negative_cached(&cache_key) {
        return None;
    }

    let poster_dest = poster_cache_path(key);
    let save_meta = |meta: MediaMetadata| -> MediaMetadata {
        if let Some(meta_path) = metadata_cache_path(&cache_key) {
            if let Some(parent) = meta_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Ok(json) = serde_json::to_string(&meta) {
                let _ = std::fs::write(meta_path, json);
            }
        }
        meta
    };

    if episode.is_some() {
        if let Some(meta) = fetch_from_tvmaze(key, episode, poster_dest.as_deref()) {
            return Some(save_meta(meta));
        }
        if let Some(meta) = fetch_from_imdb_and_wiki(key, true, poster_dest.as_deref()) {
            return Some(save_meta(meta));
        }
    } else {
        // For movies/standalone videos, query IMDb + Wikipedia/Wikidata first so recent
        // theatrical releases and movies missing from iTunes/TVMaze always resolve cleanly.
        if let Some(meta) = fetch_from_imdb_and_wiki(key, false, poster_dest.as_deref()) {
            return Some(save_meta(meta));
        }
        if let Some(meta) = fetch_from_tvmaze(key, None, poster_dest.as_deref()) {
            return Some(save_meta(meta));
        }
        if let Some(meta) = fetch_from_itunes(key, poster_dest.as_deref()) {
            return Some(save_meta(meta));
        }
    }

    mark_negative_cached(&cache_key);
    None
}

fn normalize_for_match(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric() || c.is_ascii_whitespace())
        .collect::<String>()
        .to_ascii_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn imdb_suggestion_query(query: &str) -> Option<Vec<serde_json::Value>> {
    let first_char = query
        .chars()
        .find(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())?;
    let encoded = url_encode(&query.to_ascii_lowercase());
    let url = format!("https://v3.sg.media-imdb.com/suggestion/{first_char}/{encoded}.json");
    let body = curl_get(&url, &[]).ok()?;
    let val = serde_json::from_str::<serde_json::Value>(&body).ok()?;
    val.get("d").and_then(|d| d.as_array()).cloned()
}

fn score_imdb_candidate(
    item: &serde_json::Value,
    target_title: &str,
    target_year: Option<&str>,
    prefer_tv: bool,
) -> Option<i32> {
    let title = item.get("l").and_then(|v| v.as_str())?;
    let qid = item.get("qid").and_then(|v| v.as_str()).unwrap_or("");
    if !matches!(
        qid,
        "movie" | "tvMovie" | "tvSeries" | "tvMiniSeries" | "tvSpecial"
    ) {
        return None;
    }

    let mut score: i32 = 0;
    let norm_cand = normalize_for_match(title);
    let norm_target = normalize_for_match(target_title);
    if norm_cand == norm_target {
        score += 100;
    } else if norm_cand.starts_with(&norm_target) || norm_target.starts_with(&norm_cand) {
        score += 60;
    } else if norm_cand.contains(&norm_target) {
        score += 30;
    }

    if let Some(ty) = target_year
        && let Some(cy) = item.get("y").and_then(|v| v.as_u64())
    {
        let cy_str = cy.to_string();
        if cy_str == ty {
            score += 80;
        } else {
            score -= 25;
        }
    }

    let is_tv = matches!(qid, "tvSeries" | "tvMiniSeries");
    if prefer_tv == is_tv {
        score += 25;
    }

    // Prefer lower popularity rank (higher popularity).
    if let Some(rank) = item.get("rank").and_then(|v| v.as_u64()) {
        if rank <= 100 {
            score += 25;
        } else if rank <= 1000 {
            score += 15;
        } else if rank <= 10_000 {
            score += 5;
        }
    }

    // Prefer entries that actually have a poster image.
    if item
        .get("i")
        .and_then(|i| i.get("imageUrl"))
        .and_then(|v| v.as_str())
        .is_some()
    {
        score += 10;
    }

    Some(score)
}

fn fetch_from_imdb_and_wiki(
    key: &str,
    prefer_tv: bool,
    poster_dest: Option<&Path>,
) -> Option<MediaMetadata> {
    let (clean_title, year_opt) = split_title_and_year(key);
    let mut best: Option<(i32, serde_json::Value)> = None;

    if let Some(candidates) = imdb_suggestion_query(&clean_title) {
        for item in candidates {
            if let Some(sc) =
                score_imdb_candidate(&item, &clean_title, year_opt.as_deref(), prefer_tv)
                && best.as_ref().is_none_or(|(bs, _)| sc > *bs)
            {
                best = Some((sc, item));
            }
        }
    }

    // If year was part of the title (e.g. "Scam 1992"), retry IMDb with the full key.
    let best_score = best.as_ref().map(|(s, _)| *s).unwrap_or(0);
    if year_opt.is_some()
        && best_score < 120
        && let Some(candidates) = imdb_suggestion_query(key)
    {
        for item in candidates {
            if let Some(sc) = score_imdb_candidate(&item, key, None, prefer_tv)
                && best.as_ref().is_none_or(|(bs, _)| sc > *bs)
            {
                best = Some((sc, item));
            }
        }
    }

    let (_, val) = best?;
    let title = val.get("l").and_then(|v| v.as_str())?.to_string();
    let year = val
        .get("y")
        .and_then(|v| v.as_u64())
        .map(|y| y.to_string())
        .or(year_opt);
    let raw_img_url = val
        .get("i")
        .and_then(|i| i.get("imageUrl"))
        .and_then(|v| v.as_str());
    let img_url = raw_img_url.map(|u| u.replace("._V1_.jpg", "._V1_UX600_.jpg"));

    let mut cast: Vec<String> = val
        .get("s")
        .and_then(|v| v.as_str())
        .map(|s| {
            s.split(',')
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    let mut plot = None;
    let mut wiki_poster = None;
    let mut directors = Vec::new();
    let mut writers = Vec::new();
    let mut producers = Vec::new();

    if let Some(wiki) = fetch_wikipedia_enrichment(&title, year.as_deref(), prefer_tv) {
        plot = wiki.plot;
        wiki_poster = wiki.poster_url;
        directors = wiki.directors;
        writers = wiki.writers;
        producers = wiki.producers;
        for member in wiki.cast {
            if !cast.iter().any(|c| c.eq_ignore_ascii_case(&member)) && cast.len() < 6 {
                cast.push(member);
            }
        }
    }

    let poster_url = img_url.as_deref().or(wiki_poster.as_deref());
    let poster_path = match (poster_url, poster_dest) {
        (Some(u), Some(dest)) if dest.is_file() || curl_download(u, dest).is_ok() => {
            Some(dest.to_path_buf())
        }
        _ => None,
    };

    Some(MediaMetadata {
        title,
        year,
        rating: None,
        plot,
        poster_path,
        episode_code: None,
        episode_title: None,
        episode_plot: None,
        cast,
        directors,
        writers,
        producers,
    })
}

struct WikiEnrichment {
    plot: Option<String>,
    poster_url: Option<String>,
    cast: Vec<String>,
    directors: Vec<String>,
    writers: Vec<String>,
    producers: Vec<String>,
}

fn fetch_wikipedia_enrichment(
    title: &str,
    year: Option<&str>,
    is_tv: bool,
) -> Option<WikiEnrichment> {
    const UA: [(&str, &str); 1] = [("User-Agent", "VeelaMediaPlayer/1.0")];
    let kind = if is_tv { "TV series" } else { "film" };
    let search_query = match year {
        Some(y) => format!("{title} {y} {kind}"),
        None => format!("{title} {kind}"),
    };
    let search_url = format!(
        "https://en.wikipedia.org/w/api.php?action=query&list=search&srsearch={}&srlimit=3&format=json",
        url_encode(&search_query)
    );
    let search_body = curl_get(&search_url, &UA).ok()?;
    let search_val: serde_json::Value = serde_json::from_str(&search_body).ok()?;
    let hits = search_val
        .get("query")
        .and_then(|q| q.get("search"))
        .and_then(|s| s.as_array())?;
    let page_title = hits
        .iter()
        .filter_map(|h| h.get("title").and_then(|v| v.as_str()))
        .find(|t| !t.to_ascii_lowercase().starts_with("list of "))?;

    let summary_slug = page_title.replace(' ', "_");
    let summary_url = format!(
        "https://en.wikipedia.org/api/rest_v1/page/summary/{}",
        url_encode(&summary_slug)
    );
    let summary_body = curl_get(&summary_url, &UA).ok()?;
    let summary: serde_json::Value = serde_json::from_str(&summary_body).ok()?;
    let plot = summary
        .get("extract")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let poster_url = summary
        .get("thumbnail")
        .or_else(|| summary.get("originalimage"))
        .and_then(|i| i.get("source"))
        .and_then(|v| v.as_str())
        .map(str::to_string);

    let mut cast = Vec::new();
    let mut directors = Vec::new();
    let mut writers = Vec::new();
    let mut producers = Vec::new();

    if let Some(qid) = summary.get("wikibase_item").and_then(|v| v.as_str())
        && let Some(credits) = fetch_wikidata_credits(qid)
    {
        directors = credits.directors;
        writers = credits.writers;
        producers = credits.producers;
        cast = credits.cast;
    }

    Some(WikiEnrichment {
        plot,
        poster_url,
        cast,
        directors,
        writers,
        producers,
    })
}

struct WikidataCredits {
    directors: Vec<String>,
    writers: Vec<String>,
    producers: Vec<String>,
    cast: Vec<String>,
}

fn fetch_wikidata_credits(qid: &str) -> Option<WikidataCredits> {
    const UA: [(&str, &str); 1] = [("User-Agent", "VeelaMediaPlayer/1.0")];
    let claims_url = format!(
        "https://www.wikidata.org/w/api.php?action=wbgetentities&ids={}&props=claims&format=json",
        url_encode(qid)
    );
    let body = curl_get(&claims_url, &UA).ok()?;
    let val: serde_json::Value = serde_json::from_str(&body).ok()?;
    let claims = val
        .get("entities")
        .and_then(|e| e.get(qid))
        .and_then(|e| e.get("claims"))?;

    let extract_ids = |prop: &str, limit: usize| -> Vec<String> {
        claims
            .get(prop)
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|c| {
                        c.get("mainsnak")
                            .and_then(|m| m.get("datavalue"))
                            .and_then(|d| d.get("value"))
                            .and_then(|v| v.get("id"))
                            .and_then(|id| id.as_str())
                            .map(str::to_string)
                    })
                    .take(limit)
                    .collect()
            })
            .unwrap_or_default()
    };

    let dir_ids = extract_ids("P57", 4);
    let wri_ids = extract_ids("P58", 4);
    let pro_ids = extract_ids("P162", 4);
    let cast_ids = extract_ids("P161", 6);

    let mut all_ids = Vec::new();
    for id in dir_ids
        .iter()
        .chain(wri_ids.iter())
        .chain(pro_ids.iter())
        .chain(cast_ids.iter())
    {
        if !all_ids.contains(id) {
            all_ids.push(id.clone());
        }
    }
    if all_ids.is_empty() {
        return Some(WikidataCredits {
            directors: Vec::new(),
            writers: Vec::new(),
            producers: Vec::new(),
            cast: Vec::new(),
        });
    }

    let labels_url = format!(
        "https://www.wikidata.org/w/api.php?action=wbgetentities&ids={}&props=labels&languages=en&format=json",
        all_ids.join("|")
    );
    let labels_body = curl_get(&labels_url, &UA).ok()?;
    let labels_val: serde_json::Value = serde_json::from_str(&labels_body).ok()?;
    let entities = labels_val.get("entities")?;

    let resolve = |ids: &[String]| -> Vec<String> {
        ids.iter()
            .filter_map(|id| {
                entities
                    .get(id)
                    .and_then(|e| e.get("labels"))
                    .and_then(|l| l.get("en"))
                    .and_then(|en| en.get("value"))
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
            })
            .collect()
    };

    Some(WikidataCredits {
        directors: resolve(&dir_ids),
        writers: resolve(&wri_ids),
        producers: resolve(&pro_ids),
        cast: resolve(&cast_ids),
    })
}

fn fetch_from_tvmaze(
    key: &str,
    episode: Option<(u32, u32)>,
    poster_dest: Option<&Path>,
) -> Option<MediaMetadata> {
    let encoded = url_encode(key);
    let tv_url = format!("https://api.tvmaze.com/search/shows?q={encoded}");
    let body = curl_get(&tv_url, &[]).ok()?;
    let arr = serde_json::from_str::<Vec<serde_json::Value>>(&body).ok()?;
    let val = arr.first().and_then(|item| item.get("show"))?;
    let title = val.get("name").and_then(|v| v.as_str())?;

    let show_id = val.get("id").and_then(|v| v.as_u64());
    let year = val
        .get("premiered")
        .and_then(|v| v.as_str())
        .and_then(|d| d.get(0..4))
        .map(str::to_string);
    let rating = val
        .get("rating")
        .and_then(|r| r.get("average"))
        .and_then(|v| v.as_f64())
        .map(|avg| format!("{avg:.1}"));
    let plot = val
        .get("summary")
        .and_then(|v| v.as_str())
        .map(strip_html_tags);
    let img_url = val
        .get("image")
        .and_then(|i| i.get("medium").or_else(|| i.get("original")))
        .and_then(|v| v.as_str());
    let poster_path = match (img_url, poster_dest) {
        (Some(u), Some(dest)) if dest.is_file() || curl_download(u, dest).is_ok() => {
            Some(dest.to_path_buf())
        }
        _ => None,
    };

    let mut episode_code = None;
    let mut episode_title = None;
    let mut episode_plot = None;
    let mut cast = Vec::new();
    let mut directors = Vec::new();
    let mut writers = Vec::new();
    let mut producers = Vec::new();

    if let Some(id) = show_id {
        if let Some((s, e)) = episode {
            episode_code = Some(format!("S{s:02}E{e:02}"));
            let ep_url =
                format!("https://api.tvmaze.com/shows/{id}/episodebynumber?season={s}&number={e}");
            if let Ok(ep_body) = curl_get(&ep_url, &[])
                && let Ok(ep_val) = serde_json::from_str::<serde_json::Value>(&ep_body)
            {
                episode_title = ep_val
                    .get("name")
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                episode_plot = ep_val
                    .get("summary")
                    .and_then(|v| v.as_str())
                    .map(strip_html_tags);
            }
        }
        let cast_url = format!("https://api.tvmaze.com/shows/{id}/cast");
        if let Ok(cast_body) = curl_get(&cast_url, &[])
            && let Ok(cast_arr) = serde_json::from_str::<Vec<serde_json::Value>>(&cast_body)
        {
            for item in cast_arr.iter().take(5) {
                if let Some(name) = item
                    .get("person")
                    .and_then(|p| p.get("name"))
                    .and_then(|v| v.as_str())
                {
                    cast.push(name.to_string());
                }
            }
        }
        let crew_url = format!("https://api.tvmaze.com/shows/{id}/crew");
        if let Ok(crew_body) = curl_get(&crew_url, &[])
            && let Ok(crew_arr) = serde_json::from_str::<Vec<serde_json::Value>>(&crew_body)
        {
            for item in &crew_arr {
                let role = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
                let Some(name) = item
                    .get("person")
                    .and_then(|p| p.get("name"))
                    .and_then(|v| v.as_str())
                else {
                    continue;
                };
                let target_vec = match role {
                    "Director" => &mut directors,
                    "Writer" | "Creator" | "Developer" => &mut writers,
                    "Producer" | "Executive Producer" | "Co-Executive Producer" => &mut producers,
                    _ => continue,
                };
                if !target_vec.iter().any(|n| n == name) && target_vec.len() < 4 {
                    target_vec.push(name.to_string());
                }
            }
        }
    }

    Some(MediaMetadata {
        title: title.to_string(),
        year,
        rating,
        plot,
        poster_path,
        episode_code,
        episode_title,
        episode_plot,
        cast,
        directors,
        writers,
        producers,
    })
}

fn fetch_from_itunes(key: &str, poster_dest: Option<&Path>) -> Option<MediaMetadata> {
    let encoded = url_encode(key);
    let itunes_url = format!("https://itunes.apple.com/search?term={encoded}&media=movie&limit=1");
    let body = curl_get(&itunes_url, &[]).ok()?;
    let val = serde_json::from_str::<serde_json::Value>(&body).ok()?;
    let first = val
        .get("results")
        .and_then(|r| r.as_array())
        .and_then(|a| a.first())?;
    let title = first.get("trackName").and_then(|v| v.as_str())?;
    let year = first
        .get("releaseDate")
        .and_then(|v| v.as_str())
        .and_then(|d| d.get(0..4))
        .map(str::to_string);
    let plot = first
        .get("longDescription")
        .or_else(|| first.get("shortDescription"))
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let img_url = first
        .get("artworkUrl100")
        .and_then(|v| v.as_str())
        .map(|u| u.replace("100x100bb", "400x600bb"));
    let poster_path = match (img_url.as_deref(), poster_dest) {
        (Some(u), Some(dest)) if dest.is_file() || curl_download(u, dest).is_ok() => {
            Some(dest.to_path_buf())
        }
        _ => None,
    };
    Some(MediaMetadata {
        title: title.to_string(),
        year,
        rating: None,
        plot,
        poster_path,
        episode_code: None,
        episode_title: None,
        episode_plot: None,
        cast: Vec::new(),
        directors: Vec::new(),
        writers: Vec::new(),
        producers: Vec::new(),
    })
}

fn strip_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.trim().to_string()
}

/// Searches subtitles using SubDL or OpenSubtitles when user API keys are configured
/// via `SUBDL_API_KEY` or `OPENSUBTITLES_API_KEY`.
pub fn search_subtitles(query: &str, lang: &str) -> Result<Vec<SubtitleHit>, String> {
    let encoded = url_encode(query.trim());
    if let Ok(key) = std::env::var("SUBDL_API_KEY")
        && !key.trim().is_empty()
    {
        let url = format!(
            "https://api.subdl.com/api/v1/subtitles?api_key={}&film_name={encoded}&languages={}",
            url_encode(key.trim()),
            url_encode(lang)
        );
        let body = curl_get(&url, &[])?;
        let val: serde_json::Value =
            serde_json::from_str(&body).map_err(|e| format!("Invalid SubDL response: {e}"))?;
        let mut hits = Vec::new();
        if let Some(arr) = val.get("subtitles").and_then(|v| v.as_array()) {
            for item in arr.iter().take(12) {
                let title = item
                    .get("release_name")
                    .and_then(|v| v.as_str())
                    .unwrap_or(query)
                    .to_string();
                let language = item
                    .get("language")
                    .and_then(|v| v.as_str())
                    .unwrap_or(lang)
                    .to_string();
                if let Some(sub_url) = item.get("url").and_then(|v| v.as_str()) {
                    let full = if sub_url.starts_with("http") {
                        sub_url.to_string()
                    } else {
                        format!("https://dl.subdl.com{sub_url}")
                    };
                    hits.push(SubtitleHit {
                        title,
                        language,
                        source: "SubDL".to_string(),
                        download_url: full,
                    });
                }
            }
        }
        return Ok(hits);
    }

    if let Ok(key) = std::env::var("OPENSUBTITLES_API_KEY")
        && !key.trim().is_empty()
    {
        let url = format!(
            "https://api.opensubtitles.com/api/v1/subtitles?query={encoded}&languages={}",
            url_encode(lang)
        );
        let body = curl_get(
            &url,
            &[("Api-Key", key.trim()), ("User-Agent", "Veela/1.0")],
        )?;
        let val: serde_json::Value = serde_json::from_str(&body)
            .map_err(|e| format!("Invalid OpenSubtitles response: {e}"))?;
        let mut hits = Vec::new();
        if let Some(arr) = val.get("data").and_then(|v| v.as_array()) {
            for item in arr.iter().take(12) {
                let attrs = match item.get("attributes") {
                    Some(a) => a,
                    None => continue,
                };
                let title = attrs
                    .get("release")
                    .and_then(|v| v.as_str())
                    .unwrap_or(query)
                    .to_string();
                let language = attrs
                    .get("language")
                    .and_then(|v| v.as_str())
                    .unwrap_or(lang)
                    .to_string();
                let file_id = attrs
                    .get("files")
                    .and_then(|f| f.as_array())
                    .and_then(|a| a.first())
                    .and_then(|f| f.get("file_id"))
                    .and_then(|v| v.as_u64());
                if let Some(fid) = file_id {
                    hits.push(SubtitleHit {
                        title,
                        language,
                        source: "OpenSubtitles".to_string(),
                        download_url: format!("opensubtitles:{fid}"),
                    });
                }
            }
        }
        return Ok(hits);
    }

    Err("Set SUBDL_API_KEY or OPENSUBTITLES_API_KEY to search subtitles online.".to_string())
}

/// Downloads a subtitle file from a direct URL into `dest`.
pub fn download_subtitle(url: &str, dest: &Path) -> Result<PathBuf, String> {
    if url.starts_with("opensubtitles:") {
        return Err("Direct download requires a SubDL URL or OpenSubtitles login.".to_string());
    }
    curl_download(url, dest)?;
    Ok(dest.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_title_query_strips_release_tags() {
        let p = Path::new("/videos/Interstellar.2014.2160p.UHD.BluRay.x265.mkv");
        assert_eq!(clean_title_query(p), "Interstellar 2014");
        let ep = Path::new("/videos/Scam.1992.S01E01.1080p.WEB.x264.mkv");
        assert_eq!(clean_title_query(ep), "Scam 1992");
        let odyssey = Path::new(
            "/videos/The Odyssey (2026) IMAX 1080p BluRay 10bit HEVC [Hindi DDP 5.1  English AAC 5.1] x265 (PSA-UHDMovies).mkv",
        );
        assert_eq!(clean_title_query(odyssey), "The Odyssey 2026");
        let spidey = Path::new(
            "/videos/Spider-Man.Brand.New.Day.2026.iMAX.1080p.10Bit.HEVC.WEB-DL.Hindi-English.ESub.x265-1VegaMovies.tw.mkv",
        );
        assert_eq!(clean_title_query(spidey), "Spider-Man Brand New Day 2026");
    }

    #[test]
    fn split_title_and_year_extracts_trailing_year() {
        assert_eq!(
            split_title_and_year("The Odyssey 2026"),
            ("The Odyssey".to_string(), Some("2026".to_string()))
        );
        assert_eq!(
            split_title_and_year("Spider-Man Brand New Day 2026"),
            (
                "Spider-Man Brand New Day".to_string(),
                Some("2026".to_string())
            )
        );
        assert_eq!(split_title_and_year("2012"), ("2012".to_string(), None));
    }

    #[test]
    fn score_imdb_candidate_prefers_matching_year_and_movie() {
        let movie_2026 = serde_json::json!({
            "l": "The Odyssey",
            "qid": "movie",
            "y": 2026,
            "rank": 12,
            "i": { "imageUrl": "https://example.com/a.jpg" }
        });
        let mini_1997 = serde_json::json!({
            "l": "The Odyssey",
            "qid": "tvMiniSeries",
            "y": 1997,
            "rank": 4679,
            "i": { "imageUrl": "https://example.com/b.jpg" }
        });
        let s_movie =
            score_imdb_candidate(&movie_2026, "The Odyssey", Some("2026"), false).unwrap();
        let s_mini = score_imdb_candidate(&mini_1997, "The Odyssey", Some("2026"), false).unwrap();
        assert!(s_movie > s_mini);
    }

    #[test]
    fn poster_cache_path_is_deterministic() {
        let a = poster_cache_path("Interstellar 2014");
        let b = poster_cache_path("Interstellar 2014");
        assert_eq!(a, b);
    }

    #[test]
    fn strip_html_tags_removes_markup() {
        assert_eq!(
            strip_html_tags("<p>Hello <b>world</b>!</p>"),
            "Hello world!"
        );
    }

    #[test]
    fn language_codes_and_season_episode_parse() {
        assert_eq!(language_name("eng"), "English");
        assert_eq!(language_name("en-US"), "English");
        assert_eq!(language_name("hi"), "Hindi");
        assert_eq!(language_name("jpn"), "Japanese");
        assert_eq!(language_name("pt-BR"), "Portuguese (Brazil)");
        assert_eq!(language_name("zh-Hans"), "Chinese (Simplified)");
        assert_eq!(language_name("cze"), "Czech");
        assert_eq!(
            parse_season_episode(Path::new("Scam.1992.S01E05.1080p.mkv")),
            Some((1, 5))
        );
        assert_eq!(
            parse_season_episode(Path::new("Show.S02.E07.WEB.mkv")),
            Some((2, 7))
        );
        assert_eq!(
            parse_season_episode(Path::new("Show.1x09.mp4")),
            Some((1, 9))
        );
        assert_eq!(
            parse_season_episode(Path::new("My Show Season 3 Episode 11.mkv")),
            Some((3, 11))
        );
        assert_eq!(
            parse_season_episode(Path::new("[SubsPlease] Anime - 09 (1080p).mkv")),
            Some((1, 9))
        );
    }
}
