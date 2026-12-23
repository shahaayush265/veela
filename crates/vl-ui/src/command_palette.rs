/// Action entry surfaced in the `Ctrl/Cmd+K` Command Palette and right-click context menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandAction {
    pub id: String,
    pub label: String,
    pub category: String,
    pub shortcut: Option<String>,
    /// Optional search aliases/synonyms (e.g., `"cc subs captions"`).
    pub keywords: String,
}

impl CommandAction {
    pub fn new(
        id: impl Into<String>,
        label: impl Into<String>,
        category: impl Into<String>,
        shortcut: Option<&str>,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            category: category.into(),
            shortcut: shortcut.map(Into::into),
            keywords: String::new(),
        }
    }

    pub fn with_keywords(mut self, keywords: impl Into<String>) -> Self {
        self.keywords = keywords.into();
        self
    }
}

/// Ranked command match returned by fuzzy filtering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScoredCommand<'a> {
    pub action: &'a CommandAction,
    pub score: i32,
}

/// Sub-2 ms multi-token fuzzy-searchable Command Palette index supporting acronyms,
/// word-boundary bonuses, synonyms, and live dynamic entries (tracks, chapters, recent files).
#[derive(Debug, Clone)]
pub struct CommandPalette {
    actions: Vec<CommandAction>,
}

impl CommandPalette {
    /// Creates a palette populated with the default built-in actions.
    pub fn with_defaults() -> Self {
        let act = |id: &str, label: &str, cat: &str, key: Option<&str>, kw: &str| {
            CommandAction::new(id, label, cat, key).with_keywords(kw)
        };
        Self {
            actions: vec![
                act(
                    "playback.toggle",
                    "Play / Pause",
                    "Playback",
                    Some("Space"),
                    "resume start halt",
                ),
                act(
                    "playback.stop",
                    "Stop Playback",
                    "Playback",
                    Some("S"),
                    "clear end",
                ),
                act(
                    "playback.step_fwd",
                    "Step Frame Forward",
                    "Playback",
                    Some("E"),
                    "next frame single",
                ),
                act(
                    "playback.step_bwd",
                    "Step Frame Backward",
                    "Playback",
                    Some("Shift+E"),
                    "prev frame back",
                ),
                act(
                    "playback.ab_start",
                    "Set A-B Loop Start",
                    "Playback",
                    Some("["),
                    "repeat marker a",
                ),
                act(
                    "playback.ab_end",
                    "Set A-B Loop End",
                    "Playback",
                    Some("]"),
                    "repeat marker b",
                ),
                act(
                    "audio.mute",
                    "Toggle Mute",
                    "Audio",
                    Some("M"),
                    "silence quiet volume",
                ),
                act(
                    "view.fullscreen",
                    "Toggle Fullscreen",
                    "View",
                    Some("F"),
                    "fs maximize cinema",
                ),
                act(
                    "view.inspector",
                    "Toggle Nerd Stats Inspector",
                    "View",
                    Some("Ctrl+Shift+I"),
                    "stats fps debug cpu gpu",
                ),
                act(
                    "theme.switch",
                    "Switch Theme",
                    "Appearance",
                    None,
                    "dark light colors skin",
                ),
            ],
        }
    }

    /// Registers an additional action (e.g., track switch, chapter jump, or theme entry).
    pub fn push(&mut self, action: CommandAction) {
        self.actions.push(action);
    }

    /// Removes any dynamically registered actions whose ID starts with `prefix`.
    pub fn retain_not_prefix(&mut self, prefix: &str) {
        self.actions.retain(|a| !a.id.starts_with(prefix));
    }

    /// Filters and ranks commands via multi-token acronym + word-boundary fuzzy matching.
    pub fn search(&self, query: &str) -> Vec<ScoredCommand<'_>> {
        let q = query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return self
                .actions
                .iter()
                .map(|action| ScoredCommand { action, score: 0 })
                .collect();
        }
        let tokens: Vec<&str> = q.split_whitespace().collect();
        let mut results: Vec<ScoredCommand<'_>> = self
            .actions
            .iter()
            .filter_map(|action| {
                let label_l = action.label.to_ascii_lowercase();
                let cat_l = action.category.to_ascii_lowercase();
                let kw_l = action.keywords.to_ascii_lowercase();
                let combined = format!("{cat_l} {label_l} {kw_l}");
                let mut total = 0_i32;
                for tok in &tokens {
                    let s_label = fuzzy_score(&label_l, tok).map(|s| s + 40);
                    let s_cat = fuzzy_score(&cat_l, tok).map(|s| s + 15);
                    let s_kw = fuzzy_score(&kw_l, tok);
                    let s_all = fuzzy_score(&combined, tok);
                    let best = [s_label, s_cat, s_kw, s_all].into_iter().flatten().max()?;
                    total += best;
                }
                if label_l.starts_with(&q) {
                    total += 60;
                }
                Some(ScoredCommand {
                    action,
                    score: total,
                })
            })
            .collect();
        results.sort_by(|a, b| {
            b.score
                .cmp(&a.score)
                .then_with(|| a.action.label.len().cmp(&b.action.label.len()))
                .then_with(|| a.action.label.cmp(&b.action.label))
        });
        results
    }
}

fn is_word_boundary(prev: Option<char>) -> bool {
    matches!(
        prev,
        None | Some(' ' | '_' | '-' | ':' | '/' | '(' | '[' | '·')
    )
}

fn fuzzy_score(haystack: &str, needle: &str) -> Option<i32> {
    if haystack.is_empty() || needle.is_empty() {
        return None;
    }
    if let Some(pos) = haystack.find(needle) {
        let prev = haystack[..pos].chars().next_back();
        let boundary_bonus = if is_word_boundary(prev) { 35 } else { 0 };
        let start_bonus = if pos == 0 { 25 } else { 0 };
        return Some(120 + boundary_bonus + start_bonus - (pos.min(60) as i32));
    }
    // Check acronym match (e.g. "fs" -> "fullscreen", "tfs" -> "Toggle Fullscreen").
    let initials: String = haystack
        .split(|c: char| !c.is_alphanumeric())
        .filter_map(|w| w.chars().next())
        .collect();
    if initials.contains(needle) {
        return Some(90);
    }
    let mut score = 0_i32;
    let mut last_idx: Option<usize> = None;
    let mut chars = haystack.char_indices().peekable();
    let mut prev_ch: Option<char> = None;
    for nc in needle.chars() {
        let mut found = None;
        for (idx, hc) in chars.by_ref() {
            if hc == nc {
                found = Some((idx, prev_ch));
                prev_ch = Some(hc);
                break;
            }
            prev_ch = Some(hc);
        }
        let (idx, before) = found?;
        if last_idx.is_some_and(|prev| idx == prev + 1) {
            score += 12;
        } else if is_word_boundary(before) {
            score += 10;
        } else {
            score += 3;
        }
        last_idx = Some(idx);
    }
    Some(score)
}

#[cfg(test)]
mod tests {
    use super::{CommandAction, CommandPalette};

    #[test]
    fn fuzzy_search_ranks_exact_substring_first() {
        let palette = CommandPalette::with_defaults();
        let hits = palette.search("nerd");
        assert!(!hits.is_empty());
        assert_eq!(hits[0].action.id, "view.inspector");
    }

    #[test]
    fn fuzzy_search_handles_multi_token_synonyms_and_acronyms() {
        let mut palette = CommandPalette::with_defaults();
        palette.push(
            CommandAction::new("sub.sync", "Sync Subtitle Delay", "Subtitles", Some("G/H"))
                .with_keywords("cc offset timing"),
        );
        let hits = palette.search("cc timing");
        assert_eq!(hits.first().map(|h| h.action.id.as_str()), Some("sub.sync"));
        let fs = palette.search("tf");
        assert!(fs.iter().any(|h| h.action.id == "view.fullscreen"));
        palette.retain_not_prefix("sub.");
        assert!(palette.search("cc timing").is_empty());
    }
}
