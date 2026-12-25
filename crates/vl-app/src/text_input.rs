//! Reusable text input editing state shared across Home path bar, filter bar,
//! and player modals (Open URL, Jump to Time, Library search).

use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextInputAction {
    None,
    Changed,
    Submit,
    Cancel,
}

#[derive(Debug, Clone)]
pub struct TextInputState {
    pub value: String,
    pub cursor: usize,
    pub select_all: bool,
    pub last_edit: Instant,
}

impl Default for TextInputState {
    fn default() -> Self {
        Self {
            value: String::new(),
            cursor: 0,
            select_all: false,
            last_edit: Instant::now(),
        }
    }
}

impl TextInputState {
    pub fn set(&mut self, text: impl Into<String>, select_all: bool) {
        self.value = text.into();
        self.cursor = self.value.chars().count();
        self.select_all = select_all;
        self.last_edit = Instant::now();
    }

    pub fn clear(&mut self) {
        self.value.clear();
        self.cursor = 0;
        self.select_all = false;
        self.last_edit = Instant::now();
    }

    fn byte_idx(&self, char_idx: usize) -> usize {
        self.value
            .char_indices()
            .nth(char_idx)
            .map(|(i, _)| i)
            .unwrap_or(self.value.len())
    }

    pub fn len_chars(&self) -> usize {
        self.value.chars().count()
    }

    pub fn insert(&mut self, text: &str) {
        if self.select_all {
            self.value = text.to_string();
            self.cursor = text.chars().count();
            self.select_all = false;
        } else {
            let b = self.byte_idx(self.cursor);
            self.value.insert_str(b, text);
            self.cursor += text.chars().count();
        }
        self.last_edit = Instant::now();
    }

    pub fn backspace(&mut self) {
        if self.select_all {
            self.clear();
        } else if self.cursor > 0 {
            let start = self.byte_idx(self.cursor - 1);
            let end = self.byte_idx(self.cursor);
            self.value.drain(start..end);
            self.cursor -= 1;
            self.last_edit = Instant::now();
        }
    }

    pub fn delete(&mut self) {
        if self.select_all {
            self.clear();
        } else if self.cursor < self.len_chars() {
            let start = self.byte_idx(self.cursor);
            let end = self.byte_idx(self.cursor + 1);
            self.value.drain(start..end);
            self.last_edit = Instant::now();
        }
    }

    pub fn move_left(&mut self) {
        if self.select_all {
            self.cursor = 0;
            self.select_all = false;
        } else if self.cursor > 0 {
            self.cursor -= 1;
        }
        self.last_edit = Instant::now();
    }

    pub fn move_right(&mut self) {
        let len = self.len_chars();
        if self.select_all {
            self.cursor = len;
            self.select_all = false;
        } else if self.cursor < len {
            self.cursor += 1;
        }
        self.last_edit = Instant::now();
    }

    pub fn move_home(&mut self) {
        self.cursor = 0;
        self.select_all = false;
        self.last_edit = Instant::now();
    }

    pub fn move_end(&mut self) {
        self.cursor = self.len_chars();
        self.select_all = false;
        self.last_edit = Instant::now();
    }

    pub fn select_all(&mut self) {
        self.cursor = self.len_chars();
        self.select_all = true;
        self.last_edit = Instant::now();
    }

    /// Returns true during the visible half of a ~530ms blink cycle,
    /// staying solid immediately after any keypress or click.
    pub fn caret_visible(&self) -> bool {
        let ms = self.last_edit.elapsed().as_millis();
        (ms / 530).is_multiple_of(2)
    }

    /// Handles standard text editing keys across all inputs.
    pub fn handle_key(
        &mut self,
        key: &str,
        key_char: Option<&str>,
        ctrl: bool,
        alt: bool,
        clipboard_read: impl FnOnce() -> Option<String>,
        clipboard_write: impl FnOnce(String),
    ) -> TextInputAction {
        match key {
            "escape" => {
                self.select_all = false;
                TextInputAction::Cancel
            }
            "enter" => {
                self.select_all = false;
                TextInputAction::Submit
            }
            "a" if ctrl => {
                self.select_all();
                TextInputAction::Changed
            }
            "c" if ctrl => {
                clipboard_write(self.value.clone());
                TextInputAction::None
            }
            "x" if ctrl => {
                clipboard_write(self.value.clone());
                if self.select_all {
                    self.clear();
                    return TextInputAction::Changed;
                }
                TextInputAction::None
            }
            "v" if ctrl => {
                if let Some(text) = clipboard_read() {
                    self.insert(text.trim());
                    return TextInputAction::Changed;
                }
                TextInputAction::None
            }
            "left" => {
                self.move_left();
                TextInputAction::Changed
            }
            "right" => {
                self.move_right();
                TextInputAction::Changed
            }
            "home" => {
                self.move_home();
                TextInputAction::Changed
            }
            "end" => {
                self.move_end();
                TextInputAction::Changed
            }
            "backspace" => {
                self.backspace();
                TextInputAction::Changed
            }
            "delete" => {
                self.delete();
                TextInputAction::Changed
            }
            _ => {
                if !ctrl
                    && !alt
                    && let Some(s) = key_char
                {
                    self.insert(s);
                    TextInputAction::Changed
                } else {
                    TextInputAction::None
                }
            }
        }
    }

    pub fn display_with_caret(&self) -> String {
        if self.select_all {
            self.value.clone()
        } else {
            let ci = self.cursor.min(self.len_chars());
            let b = self.byte_idx(ci);
            let caret = if self.caret_visible() { "│" } else { " " };
            format!("{}{}{}", &self.value[..b], caret, &self.value[b..])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn select_all_replace_and_cursor_movement_work() {
        let mut ti = TextInputState::default();
        ti.set("/home/user/Videos", true);
        assert!(ti.select_all);
        ti.insert("/tmp");
        assert_eq!(ti.value, "/tmp");
        assert!(!ti.select_all);
        ti.move_home();
        ti.insert("a");
        assert_eq!(ti.value, "a/tmp");
        ti.delete();
        assert_eq!(ti.value, "atmp");
        ti.backspace();
        assert_eq!(ti.value, "tmp");
        ti.move_end();
        ti.insert("/ok");
        assert_eq!(ti.value, "tmp/ok");
        assert_eq!(ti.display_with_caret(), "tmp/ok│");
    }

    #[test]
    fn handle_key_supports_clipboard_and_navigation() {
        let mut ti = TextInputState::default();
        let mut copied = String::new();
        assert_eq!(
            ti.handle_key(
                "v",
                None,
                true,
                false,
                || Some("hello".into()),
                |s| {
                    copied = s;
                }
            ),
            TextInputAction::Changed
        );
        assert_eq!(ti.value, "hello");
        assert_eq!(
            ti.handle_key("a", None, true, false, || None, |_| {}),
            TextInputAction::Changed
        );
        assert!(ti.select_all);
        assert_eq!(
            ti.handle_key(
                "c",
                None,
                true,
                false,
                || None,
                |s| {
                    copied = s;
                }
            ),
            TextInputAction::None
        );
        assert_eq!(copied, "hello");
        assert_eq!(
            ti.handle_key("enter", None, false, false, || None, |_| {}),
            TextInputAction::Submit
        );
        assert_eq!(
            ti.handle_key("escape", None, false, false, || None, |_| {}),
            TextInputAction::Cancel
        );
    }
}
