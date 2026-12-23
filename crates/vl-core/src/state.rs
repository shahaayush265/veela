use crate::ids::{SeekEpoch, TrackId};
use crate::media::{HwAccelKind, MediaProbeResult};
use serde::{Deserialize, Serialize};

/// Coarse lifecycle states of the playback coordinator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum PlaybackState {
    #[default]
    Idle,
    Probing,
    Buffering,
    Ready,
    Playing,
    Paused,
    Seeking,
    Draining,
    Ended,
    Failed,
}

/// Two-tier seek precision: fast keyframe while scrubbing, exact decode on release.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum SeekMode {
    KeyframeFast,
    #[default]
    Exact,
}

/// Dual-path video presentation mode exposed by `vl-render`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum PresentationMode {
    /// OS compositor subsurface beneath transparent GPUI chrome (zero-copy HDR).
    #[default]
    NativeSubsurface,
    /// Shared GPU texture imported directly into GPUI scene graph (PiP / mini / compare).
    EmbeddedTexture,
    /// CPU-scaled BGRA upload fallback.
    SoftwareFallback,
}

/// Optional A-B repeat range in microseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AbLoop {
    pub start_us: Option<i64>,
    pub end_us: Option<i64>,
}

impl AbLoop {
    /// Returns true when both bounds form a valid non-empty range.
    pub fn is_active(&self) -> bool {
        matches!((self.start_us, self.end_us), (Some(a), Some(b)) if b > a)
    }
}

/// Live telemetry shown inside the Nerd Stats Inspector (`Ctrl/Cmd+Shift+I`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct NerdStats {
    pub video_codec: String,
    pub audio_codec: String,
    pub resolution: (u32, u32),
    pub fps: f32,
    pub hw_accel: HwAccelKind,
    pub zero_copy_active: bool,
    pub presenter_mode: PresentationMode,
    pub hdr_active: bool,
    pub av_drift_ms: f32,
    pub dropped_frames: u64,
    pub cache_bytes: u64,
    pub bitrate_bps: u64,
}

/// Immutable state snapshot pushed (coalesced) from `vl-engine` to `vl-ui`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlaybackSnapshot {
    pub state: PlaybackState,
    pub epoch: SeekEpoch,
    pub position_us: i64,
    pub duration_us: Option<i64>,
    pub buffered_until_us: Option<i64>,
    pub volume: f32,
    pub muted: bool,
    pub speed: f64,
    pub audio_delay_ms: i32,
    pub subtitle_delay_ms: i32,
    pub active_video_track: Option<TrackId>,
    pub active_audio_track: Option<TrackId>,
    pub active_subtitle_track: Option<TrackId>,
    pub secondary_subtitle_track: Option<TrackId>,
    pub ab_loop: AbLoop,
    pub probe: Option<MediaProbeResult>,
    pub last_error: Option<String>,
}

impl Default for PlaybackSnapshot {
    fn default() -> Self {
        Self {
            state: PlaybackState::Idle,
            epoch: SeekEpoch(0),
            position_us: 0,
            duration_us: None,
            buffered_until_us: None,
            volume: 1.0,
            muted: false,
            speed: 1.0,
            audio_delay_ms: 0,
            subtitle_delay_ms: 0,
            active_video_track: None,
            active_audio_track: None,
            active_subtitle_track: None,
            secondary_subtitle_track: None,
            ab_loop: AbLoop {
                start_us: None,
                end_us: None,
            },
            probe: None,
            last_error: None,
        }
    }
}
