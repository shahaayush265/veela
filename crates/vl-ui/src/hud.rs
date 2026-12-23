use vl_core::{PlaybackCommand, SeekMode};

/// Formats microseconds as fixed-width `tabular-nums`-friendly timecode (`MM:SS` or `HH:MM:SS`).
pub fn format_timecode(us: i64) -> String {
    let total_secs = us.max(0) / 1_000_000;
    let hours = total_secs / 3_600;
    let minutes = (total_secs % 3_600) / 60;
    let seconds = total_secs % 60;
    if hours > 0 {
        format!("{hours:02}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
}

/// Floating Glass HUD interaction state with two-tier seek emission and auto-hide logic.
#[derive(Debug, Clone)]
pub struct HudModel {
    pub visible: bool,
    pub auto_hide_after_ms: u64,
    pub idle_ms: u64,
    pub scrubbing: bool,
    pub scrub_preview_us: Option<i64>,
}

impl HudModel {
    /// Creates a visible HUD model with the requested idle fade timeout.
    pub fn new(auto_hide_after_ms: u64) -> Self {
        Self {
            visible: true,
            auto_hide_after_ms,
            idle_ms: 0,
            scrubbing: false,
            scrub_preview_us: None,
        }
    }

    /// Reveals the HUD on pointer/key activity.
    pub fn wake(&mut self) {
        self.visible = true;
        self.idle_ms = 0;
    }

    /// Advances idle timer; never hides while scrubbing.
    pub fn tick_idle(&mut self, elapsed_ms: u64, is_playing: bool) {
        if !is_playing || self.scrubbing {
            self.visible = true;
            self.idle_ms = 0;
            return;
        }
        self.idle_ms = self.idle_ms.saturating_add(elapsed_ms);
        if self.idle_ms >= self.auto_hide_after_ms {
            self.visible = false;
        }
    }

    /// Begins/updates a scrub bar drag, emitting a fast keyframe seek command.
    pub fn drag_scrub(&mut self, target_us: i64) -> PlaybackCommand {
        self.scrubbing = true;
        self.visible = true;
        self.idle_ms = 0;
        self.scrub_preview_us = Some(target_us.max(0));
        PlaybackCommand::SeekTo {
            target_us: target_us.max(0),
            mode: SeekMode::KeyframeFast,
        }
    }

    /// Finishes a scrub drag, emitting an exact frame seek command.
    pub fn release_scrub(&mut self, target_us: i64) -> PlaybackCommand {
        self.scrubbing = false;
        self.scrub_preview_us = None;
        PlaybackCommand::SeekTo {
            target_us: target_us.max(0),
            mode: SeekMode::Exact,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{HudModel, format_timecode};
    use vl_core::{PlaybackCommand, SeekMode};

    #[test]
    fn formats_timecodes_cleanly() {
        assert_eq!(format_timecode(0), "00:00");
        assert_eq!(format_timecode(65_000_000), "01:05");
        assert_eq!(format_timecode(3_723_000_000), "01:02:03");
    }

    #[test]
    fn two_tier_scrub_emits_fast_then_exact() {
        let mut hud = HudModel::new(2_200);
        assert_eq!(
            hud.drag_scrub(12_000_000),
            PlaybackCommand::SeekTo {
                target_us: 12_000_000,
                mode: SeekMode::KeyframeFast
            }
        );
        hud.tick_idle(5_000, true);
        assert!(hud.visible);
        assert_eq!(
            hud.release_scrub(12_340_000),
            PlaybackCommand::SeekTo {
                target_us: 12_340_000,
                mode: SeekMode::Exact
            }
        );
    }
}
