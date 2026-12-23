//! Pure-Rust SRT / WebVTT → ASS converter and sidecar subtitle discovery.
//!
//! Converting SRT/VTT into ASS lets `libass` render every format uniformly with
//! native-DPI font shaping, outline, shadow, and dual top/bottom alignment.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Vertical slot for simultaneous dual-subtitle playback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubtitleSlot {
    /// Bottom-center (`\an2`).
    Primary,
    /// Top-center (`\an8`).
    Secondary,
}

/// Checks whether `path` has a supported subtitle file extension.
pub fn is_subtitle_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "ass" | "ssa" | "srt" | "vtt"
            )
        })
}

/// Discovers matching sidecar subtitle files next to `video_path` (e.g., `movie.srt`, `movie.en.ass`).
pub fn discover_sidecar_subtitles(video_path: &Path) -> Vec<PathBuf> {
    let (Some(parent), Some(stem)) = (video_path.parent(), video_path.file_stem()) else {
        return Vec::new();
    };
    let stem_lower = stem.to_string_lossy().to_ascii_lowercase();
    let Ok(entries) = std::fs::read_dir(parent) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() || !is_subtitle_file(&path) {
            continue;
        }
        let Some(name_stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let lower = name_stem.to_ascii_lowercase();
        if lower == stem_lower || lower.starts_with(&format!("{stem_lower}.")) {
            found.push(path);
        }
    }
    found.sort();
    found
}

/// Converts raw bytes (UTF-8 with optional BOM, or fallback Latin-1) into UTF-8 text.
pub fn decode_subtitle_bytes(bytes: &[u8]) -> String {
    let stripped = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    match std::str::from_utf8(stripped) {
        Ok(s) => s.to_string(),
        Err(_) => stripped.iter().map(|&b| char::from(b)).collect(),
    }
}

/// Normalizes `.ass`/`.ssa` (pass-through) or converts `.srt`/`.vtt` into ASS script text.
pub fn normalize_to_ass(path: &Path, raw: &[u8], slot: SubtitleSlot) -> String {
    let text = decode_subtitle_bytes(raw);
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "ass" | "ssa" => text,
        "vtt" => srt_or_vtt_to_ass(&text, slot, true),
        _ => srt_or_vtt_to_ass(&text, slot, false),
    }
}

/// Converts SRT or WebVTT text into a clean ASS v4+ script for `libass`.
pub fn srt_or_vtt_to_ass(input: &str, slot: SubtitleSlot, is_vtt: bool) -> String {
    let alignment = match slot {
        SubtitleSlot::Primary => 2,
        SubtitleSlot::Secondary => 8,
    };
    let margin_v = match slot {
        SubtitleSlot::Primary => 52,
        SubtitleSlot::Secondary => 42,
    };

    let mut out = format!(
        "[Script Info]\n\
         ScriptType: v4.00+\n\
         PlayResX: 1920\n\
         PlayResY: 1080\n\
         WrapStyle: 0\n\
         ScaledBorderAndShadow: yes\n\n\
         [V4+ Styles]\n\
         Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
         Style: Default,Sans,56,&H00FFFFFF,&H000000FF,&H00121418,&H90000000,0,0,0,0,100,100,0,0,1,3.2,1.6,{alignment},80,80,{margin_v},1\n\n\
         [Events]\n\
         Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n"
    );

    let normalized = input.replace("\r\n", "\n").replace('\r', "\n");
    let mut seen_cues: HashSet<(i64, i64, String)> = HashSet::new();
    let mut block: Vec<&str> = Vec::new();
    let mut flush_block = |lines: &mut Vec<&str>| {
        if lines.is_empty() {
            return;
        }
        if is_vtt
            && (lines[0].starts_with("WEBVTT")
                || lines[0].starts_with("NOTE")
                || lines[0].starts_with("STYLE"))
        {
            lines.clear();
            return;
        }
        let Some(arrow_idx) = lines.iter().position(|l| l.contains("-->")) else {
            lines.clear();
            return;
        };
        let timing = lines[arrow_idx];
        let Some((start_raw, end_rest)) = timing.split_once("-->") else {
            lines.clear();
            return;
        };
        let end_raw = end_rest.split_whitespace().next().unwrap_or(end_rest);
        let (Some(start_ms), Some(end_ms)) =
            (parse_timestamp_ms(start_raw), parse_timestamp_ms(end_raw))
        else {
            lines.clear();
            return;
        };
        if end_ms <= start_ms || arrow_idx + 1 >= lines.len() {
            lines.clear();
            return;
        }
        let body = lines[arrow_idx + 1..]
            .iter()
            .map(|l| convert_srt_inline_to_ass(l))
            .collect::<Vec<_>>()
            .join("\\N");
        lines.clear();
        if body.trim().is_empty() || !seen_cues.insert((start_ms, end_ms, body.clone())) {
            return;
        }
        out.push_str(&format!(
            "Dialogue: 0,{},{},Default,,0,0,0,,{}\n",
            format_ass_time(start_ms),
            format_ass_time(end_ms),
            body
        ));
    };

    for raw_line in normalized.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            flush_block(&mut block);
        } else {
            block.push(trimmed);
        }
    }
    flush_block(&mut block);
    out
}

fn parse_timestamp_ms(raw: &str) -> Option<i64> {
    let clean = raw.trim().replace(',', ".");
    let (hms, ms_part) = clean.split_once('.')?;
    let ms_str: String = ms_part.chars().take(3).collect();
    let ms: i64 = format!("{ms_str:0<3}").parse().ok()?;
    let parts: Vec<i64> = hms.split(':').filter_map(|p| p.parse().ok()).collect();
    let secs = match parts.as_slice() {
        [h, m, s] => h * 3600 + m * 60 + s,
        [m, s] => m * 60 + s,
        _ => return None,
    };
    Some(secs * 1000 + ms)
}

fn format_ass_time(ms: i64) -> String {
    let clamped = ms.max(0);
    let cs_total = clamped / 10;
    let cs = cs_total % 100;
    let s_total = cs_total / 100;
    let s = s_total % 60;
    let m_total = s_total / 60;
    let m = m_total % 60;
    let h = m_total / 60;
    format!("{h}:{m:02}:{s:02}.{cs:02}")
}

/// Converts SRT/SubRip/WebVTT inline HTML formatting (`<i>`, `<b>`, `<u>`, `<s>`, `<font color>`,
/// `<br>`, HTML entities) into ASS override tags while preserving valid `{\...}` ASS tags
/// (such as `{\an8}`) and escaping literal braces/unclosed `<`.
pub fn convert_srt_inline_to_ass(input: &str) -> String {
    let normalized = input.replace("\r\n", "\n").replace('\r', "\n");
    let mut out = String::with_capacity(normalized.len() + 16);
    let bytes = normalized.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        let ch = normalized[i..].chars().next().expect("valid char boundary");
        let ch_len = ch.len_utf8();
        match ch {
            '\n' => {
                out.push_str("\\N");
                i += ch_len;
            }
            '{' => {
                // Preserve valid ASS override tags like `{\an8}` verbatim; escape literal `{`.
                if bytes.get(i + 1) == Some(&b'\\')
                    && let Some(rel_end) = normalized[i..].find('}')
                    && rel_end <= 128
                {
                    out.push_str(&normalized[i..=i + rel_end]);
                    i += rel_end + 1;
                } else {
                    out.push('(');
                    i += ch_len;
                }
            }
            '}' => {
                out.push(')');
                i += ch_len;
            }
            '<' => {
                let next_is_tag = bytes
                    .get(i + 1)
                    .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'/');
                if next_is_tag
                    && let Some(rel_end) = normalized[i + 1..].find('>')
                    && rel_end <= 128
                {
                    let inner = normalized[i + 1..i + 1 + rel_end].trim();
                    emit_html_tag_as_ass(inner, &mut out);
                    i += rel_end + 2;
                } else {
                    out.push('<');
                    i += ch_len;
                }
            }
            '&' => {
                if let Some((decoded, consumed)) = decode_html_entity(&normalized[i..]) {
                    out.push_str(decoded);
                    i += consumed;
                } else {
                    out.push('&');
                    i += ch_len;
                }
            }
            _ => {
                out.push(ch);
                i += ch_len;
            }
        }
    }
    out
}

fn emit_html_tag_as_ass(raw_tag: &str, out: &mut String) {
    let trimmed = raw_tag.trim().trim_end_matches('/').trim();
    if trimmed.is_empty() {
        return;
    }
    let (closing, rest) = if let Some(after) = trimmed.strip_prefix('/') {
        (true, after.trim())
    } else {
        (false, trimmed)
    };
    let (name_raw, attrs) = rest
        .split_once(|c: char| c.is_ascii_whitespace() || c == '.')
        .unwrap_or((rest, ""));
    let name = name_raw.to_ascii_lowercase();
    match (closing, name.as_str()) {
        (false, "i" | "em") => out.push_str("{\\i1}"),
        (true, "i" | "em") => out.push_str("{\\i0}"),
        (false, "b" | "strong") => out.push_str("{\\b1}"),
        (true, "b" | "strong") => out.push_str("{\\b0}"),
        (false, "u") => out.push_str("{\\u1}"),
        (true, "u") => out.push_str("{\\u0}"),
        (false, "s" | "del" | "strike") => out.push_str("{\\s1}"),
        (true, "s" | "del" | "strike") => out.push_str("{\\s0}"),
        (false, "br") => out.push_str("\\N"),
        (false, "font") => {
            if let Some(bgr) = parse_font_color_bgr(attrs) {
                out.push_str(&format!("{{\\1c&H{bgr}&}}"));
            }
        }
        (true, "font") => out.push_str("{\\1c}"),
        _ => {}
    }
}

fn parse_font_color_bgr(attrs: &str) -> Option<String> {
    let lower = attrs.to_ascii_lowercase();
    let idx = lower.find("color")?;
    let after = attrs[idx + 5..].trim_start();
    let after = after.strip_prefix('=')?.trim_start();
    let val = if let Some(q) = after.strip_prefix('"') {
        q.split('"').next()?
    } else if let Some(q) = after.strip_prefix('\'') {
        q.split('\'').next()?
    } else {
        after.split_whitespace().next()?
    }
    .trim();
    if let Some(hex) = val.strip_prefix('#') {
        if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            let r = &hex[0..2];
            let g = &hex[2..4];
            let b = &hex[4..6];
            return Some(format!("{b}{g}{r}").to_ascii_uppercase());
        }
        if hex.len() == 3 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            let r = &hex[0..1];
            let g = &hex[1..2];
            let b = &hex[2..3];
            return Some(format!("{b}{b}{g}{g}{r}{r}").to_ascii_uppercase());
        }
        return None;
    }
    let bgr = match val.to_ascii_lowercase().as_str() {
        "white" => "FFFFFF",
        "yellow" => "00FFFF",
        "red" => "0000FF",
        "green" => "008000",
        "lime" => "00FF00",
        "cyan" | "aqua" => "FFFF00",
        "blue" => "FF0000",
        "magenta" | "fuchsia" => "FF00FF",
        "orange" => "00A5FF",
        "gray" | "grey" => "808080",
        "black" => "000000",
        _ => return None,
    };
    Some(bgr.to_string())
}

fn decode_html_entity(s: &str) -> Option<(&'static str, usize)> {
    let semi = s.find(';')?;
    if semi > 10 {
        return None;
    }
    let entity = &s[..=semi];
    let decoded = match entity {
        "&amp;" => "&",
        "&lt;" => "<",
        "&gt;" => ">",
        "&quot;" => "\"",
        "&apos;" | "&#39;" | "&#x27;" | "&#X27;" => "'",
        "&nbsp;" | "&#160;" => " ",
        _ => return None,
    };
    Some((decoded, entity.len()))
}

#[cfg(test)]
mod tests {
    use super::{SubtitleSlot, is_subtitle_file, srt_or_vtt_to_ass};
    use std::path::Path;

    #[test]
    fn converts_srt_and_vtt_with_inline_tags_and_dual_alignment() {
        let srt = "1\n00:00:01,500 --> 00:00:03,250\n<i>Hello</i> world\nLine two\n \n2\n00:00:01,500 --> 00:00:03,250\n<i>Hello</i> world\nLine two\n";
        let ass = srt_or_vtt_to_ass(srt, SubtitleSlot::Primary, false);
        assert!(ass.contains(",2,80,80,52,1"));
        assert_eq!(ass.matches("Dialogue:").count(), 1);
        assert!(ass.contains(
            "Dialogue: 0,0:00:01.50,0:00:03.25,Default,,0,0,0,,{\\i1}Hello{\\i0} world\\NLine two"
        ));

        let vtt = "WEBVTT\n\n00:02.000 --> 00:04.500\n<b>Top</b> cue\n";
        let ass2 = srt_or_vtt_to_ass(vtt, SubtitleSlot::Secondary, true);
        assert!(ass2.contains(",8,80,80,42,1"));
        assert!(
            ass2.contains("Dialogue: 0,0:00:02.00,0:00:04.50,Default,,0,0,0,,{\\b1}Top{\\b0} cue")
        );
    }

    #[test]
    fn converts_rich_inline_html_tags_entities_and_preserves_ass_pos() {
        let s = super::convert_srt_inline_to_ass(
            "{\\an8}<I >Hello</ i> <font color=\"#ff8000\">world</font> &amp; x < 5 <s>no</s><br/><i>end</i>",
        );
        assert_eq!(
            s,
            "{\\an8}{\\i1}Hello{\\i0} {\\1c&H0080FF&}world{\\1c} & x < 5 {\\s1}no{\\s0}\\N{\\i1}end{\\i0}"
        );
        assert_eq!(
            super::convert_srt_inline_to_ass("Don&#39;t {shout}"),
            "Don't (shout)"
        );
        assert_eq!(
            super::convert_srt_inline_to_ass("&lt;i&gt;raw&lt;/i&gt;"),
            "<i>raw</i>"
        );
    }

    #[test]
    fn recognizes_subtitle_extensions() {
        assert!(is_subtitle_file(Path::new("show.EN.ASS")));
        assert!(is_subtitle_file(Path::new("movie.srt")));
        assert!(is_subtitle_file(Path::new("clip.vtt")));
        assert!(!is_subtitle_file(Path::new("movie.mkv")));
    }
}
