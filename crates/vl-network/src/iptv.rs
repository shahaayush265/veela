//! Pure-Rust IPTV M3U / M3U8 playlist parser with group filtering and attribute extraction.

use serde::{Deserialize, Serialize};

/// Single channel/stream entry parsed from an `#EXTM3U` playlist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IptvChannel {
    pub name: String,
    pub url: String,
    pub group: Option<String>,
    pub tvg_id: Option<String>,
    pub tvg_logo: Option<String>,
    pub duration_secs: i64,
}

/// Parses M3U / M3U8 playlist text defensively (ignores malformed lines without panicking).
pub fn parse_m3u(input: &str) -> Vec<IptvChannel> {
    let mut channels = Vec::new();
    let mut pending: Option<IptvChannel> = None;

    for raw_line in input.lines() {
        let line = raw_line.trim().trim_start_matches('\u{feff}');
        if line.is_empty() || line.starts_with("#EXTM3U") || line.starts_with("#EXTVLCOPT") {
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXTINF:") {
            let (meta, title) = split_extinf(rest);
            let duration_secs = meta
                .split_whitespace()
                .next()
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(-1);
            pending = Some(IptvChannel {
                name: title.trim().to_string(),
                url: String::new(),
                group: extract_attr(meta, "group-title"),
                tvg_id: extract_attr(meta, "tvg-id"),
                tvg_logo: extract_attr(meta, "tvg-logo"),
                duration_secs,
            });
            continue;
        }
        if line.starts_with('#') {
            continue;
        }
        if let Some(mut ch) = pending.take() {
            if ch.name.is_empty() {
                ch.name = line.to_string();
            }
            ch.url = line.to_string();
            channels.push(ch);
        } else {
            channels.push(IptvChannel {
                name: line.to_string(),
                url: line.to_string(),
                group: None,
                tvg_id: None,
                tvg_logo: None,
                duration_secs: -1,
            });
        }
    }
    channels
}

/// Splits `#EXTINF` metadata from display title on the first unquoted comma.
fn split_extinf(s: &str) -> (&str, &str) {
    let mut in_quotes = false;
    for (idx, ch) in s.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            ',' if !in_quotes => return (&s[..idx], &s[idx + 1..]),
            _ => {}
        }
    }
    (s, "")
}

fn extract_attr(meta: &str, key: &str) -> Option<String> {
    let needle = format!("{key}=\"");
    let start = meta.find(&needle)? + needle.len();
    let rest = &meta[start..];
    let end = rest.find('"')?;
    let val = rest[..end].trim();
    (!val.is_empty()).then(|| val.to_string())
}

#[cfg(test)]
mod tests {
    use super::parse_m3u;

    #[test]
    fn parses_iptv_m3u_with_quoted_commas_and_groups() {
        let m3u = "\u{feff}#EXTM3U\n\
#EXTINF:-1 tvg-id=\"news1\" tvg-logo=\"https://logo/1.png\" group-title=\"News, World\",Global News HD\n\
https://streams.example.com/news.m3u8\n\
#EXTINF:120,Sample Clip\n\
http://example.com/clip.mp4\n";
        let list = parse_m3u(m3u);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].name, "Global News HD");
        assert_eq!(list[0].group.as_deref(), Some("News, World"));
        assert_eq!(list[0].tvg_id.as_deref(), Some("news1"));
        assert_eq!(list[1].duration_secs, 120);
    }
}
