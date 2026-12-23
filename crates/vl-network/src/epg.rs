//! Minimal, defensive XMLTV EPG parser extracting channel schedules cleanly.

use serde::{Deserialize, Serialize};

/// Single broadcast programme parsed from an XMLTV EPG feed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EpgProgram {
    pub channel_id: String,
    pub start: String,
    pub stop: String,
    pub title: String,
    pub description: Option<String>,
}

/// Parses `<programme>` entries from XMLTV text without pulling a heavy XML dependency.
pub fn parse_xmltv(xml: &str) -> Vec<EpgProgram> {
    let mut programs = Vec::new();
    let mut cursor = xml;
    while let Some(open_pos) = cursor.find("<programme ") {
        let after_open = &cursor[open_pos + 11..];
        let Some(tag_end) = after_open.find('>') else {
            break;
        };
        let attrs = &after_open[..tag_end];
        let body_start = &after_open[tag_end + 1..];
        let Some(close_pos) = body_start.find("</programme>") else {
            break;
        };
        let body = &body_start[..close_pos];
        cursor = &body_start[close_pos + 12..];

        let Some(channel_id) = xml_attr(attrs, "channel") else {
            continue;
        };
        let start = xml_attr(attrs, "start").unwrap_or_default();
        let stop = xml_attr(attrs, "stop").unwrap_or_default();
        let title = xml_tag_text(body, "title").unwrap_or_default();
        let description = xml_tag_text(body, "desc");
        if !title.is_empty() {
            programs.push(EpgProgram {
                channel_id,
                start,
                stop,
                title,
                description,
            });
        }
    }
    programs
}

fn xml_attr(attrs: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=\"");
    let start = attrs.find(&needle)? + needle.len();
    let rest = &attrs[start..];
    let end = rest.find('"')?;
    Some(decode_entities(&rest[..end]))
}

fn xml_tag_text(body: &str, tag: &str) -> Option<String> {
    let prefix = format!("<{tag}");
    let open = body.find(&prefix)?;
    let rest = &body[open..];
    let gt = rest.find('>')?;
    let inner = &rest[gt + 1..];
    let close_tag = format!("</{tag}>");
    let end = inner.find(&close_tag)?;
    let text = decode_entities(inner[..end].trim());
    (!text.is_empty()).then_some(text)
}

fn decode_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

#[cfg(test)]
mod tests {
    use super::parse_xmltv;

    #[test]
    fn parses_xmltv_programmes_and_entities() {
        let xml = r#"<tv><programme start="20261219120000 +0000" stop="20261219130000 +0000" channel="news1">
            <title lang="en">Tech &amp; Science</title>
            <desc>Deep dive into Rust &lt;3</desc>
        </programme></tv>"#;
        let out = parse_xmltv(xml);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].channel_id, "news1");
        assert_eq!(out[0].title, "Tech & Science");
        assert_eq!(
            out[0].description.as_deref(),
            Some("Deep dive into Rust <3")
        );
    }
}
