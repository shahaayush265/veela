use crate::error::RvResult;
use crate::ids::{SeekEpoch, TrackId};
use crate::media::{MediaProbeResult, MediaSource};
use crate::state::{NerdStats, PlaybackState, PresentationMode, SeekMode};
use std::path::PathBuf;

/// Typed commands sent from UI / IPC / MPRIS into the `vl-engine` coordinator thread.
#[derive(Debug, Clone, PartialEq)]
pub enum PlaybackCommand {
    Open {
        source: MediaSource,
        auto_play: bool,
        start_us: i64,
    },
    Play,
    Pause,
    TogglePlayPause,
    Stop,
    SeekTo {
        target_us: i64,
        mode: SeekMode,
    },
    SeekRelative {
        delta_us: i64,
        mode: SeekMode,
    },
    StepFrame {
        forward: bool,
    },
    SetVolume(f32),
    SetMuted(bool),
    ToggleMute,
    SetSpeed(f64),
    SetAudioDelayMs(i32),
    SetSubtitleDelayMs(i32),
    SelectAudioTrack(Option<TrackId>),
    SelectVideoTrack(Option<TrackId>),
    SelectSubtitleTrack(Option<TrackId>),
    SelectSecondarySubtitleTrack(Option<TrackId>),
    LoadExternalSubtitle(PathBuf),
    SetAbLoopStart,
    SetAbLoopEnd,
    ClearAbLoop,
    Shutdown,
}

/// Coalesced events emitted from `vl-engine` back to `vl-ui` / remote control surfaces.
#[derive(Debug, Clone, PartialEq)]
pub enum PlaybackEvent {
    StateChanged(PlaybackState),
    MediaProbed(Box<MediaProbeResult>),
    PositionUpdated {
        epoch: SeekEpoch,
        position_us: i64,
        buffered_until_us: Option<i64>,
    },
    SeekCommitted {
        epoch: SeekEpoch,
        position_us: i64,
        mode: SeekMode,
    },
    VolumeChanged {
        volume: f32,
        muted: bool,
    },
    SpeedChanged(f64),
    AudioDelayChanged(i32),
    SubtitleDelayChanged(i32),
    TracksChanged {
        audio: Option<TrackId>,
        subtitle: Option<TrackId>,
        secondary_subtitle: Option<TrackId>,
    },
    AbLoopChanged {
        start_us: Option<i64>,
        end_us: Option<i64>,
    },
    StatsUpdated(Box<NerdStats>),
    Error(String),
}

/// Decoupled media backend interface implemented by `vl-ffmpeg` (production) and
/// synthetic test engines (Phase 0).
pub trait MediaEngine: Send {
    /// Human-readable engine name for logs and Nerd Stats.
    fn name(&self) -> &'static str;

    /// Probes and prepares a media source for playback.
    fn open(&mut self, source: &MediaSource) -> RvResult<MediaProbeResult>;

    /// Starts or resumes decoding/presentation.
    fn play(&mut self) -> RvResult<()>;

    /// Pauses decoding/presentation without tearing down GPU surfaces.
    fn pause(&mut self) -> RvResult<()>;

    /// Stops playback and releases buffers and hardware decode contexts.
    fn stop(&mut self) -> RvResult<()>;

    /// Seeks to `target_us`, fencing all in-flight pipeline work with `epoch`.
    fn seek(&mut self, epoch: SeekEpoch, target_us: i64, mode: SeekMode) -> RvResult<i64>;

    /// Steps a single video frame forward or backward.
    fn step_frame(&mut self, epoch: SeekEpoch, forward: bool) -> RvResult<i64>;

    /// Advances backend housekeeping and returns the latest position if active.
    fn poll_position_us(&mut self) -> Option<i64>;

    /// Switches active audio track.
    fn set_audio_track(&mut self, track: Option<TrackId>) -> RvResult<()>;

    /// Switches active video track.
    fn set_video_track(&mut self, _track: Option<TrackId>) -> RvResult<()> {
        Ok(())
    }

    /// Updates live audio sync delay in milliseconds.
    fn set_audio_delay_ms(&mut self, _delay_ms: i32) -> RvResult<()> {
        Ok(())
    }

    /// Switches primary or secondary subtitle track.
    fn set_subtitle_track(&mut self, track: Option<TrackId>, secondary: bool) -> RvResult<()>;

    /// Updates playback rate (`0.1..=16.0`).
    fn set_speed(&mut self, speed: f64) -> RvResult<()>;

    /// Updates gain (`0.0..=2.0`) and mute flag.
    fn set_volume(&mut self, volume: f32, muted: bool) -> RvResult<()>;

    /// Collects current telemetry snapshot.
    fn stats(&self) -> NerdStats;

    /// Returns `true` if the backend updates `MasterClock` directly (so the coordinator must not
    /// write stale snapshots back over a newer real-time audio clock value).
    fn owns_clock(&self) -> bool {
        false
    }
}

/// Platform-agnostic video presentation contract implemented in `vl-render`.
pub trait VideoPresenter: Send {
    /// Active presentation mode (`NativeSubsurface`, `EmbeddedTexture`, or `SoftwareFallback`).
    fn mode(&self) -> PresentationMode;

    /// Resizes viewport geometry in physical pixels.
    fn resize(&mut self, width: u32, height: u32, scale_factor: f32) -> RvResult<()>;

    /// Returns true if the active surface accepts true HDR passthrough without SDR clamping.
    fn supports_hdr_passthrough(&self) -> bool;

    /// Triggers a redraw/present of the latest composited frame.
    fn present(&mut self) -> RvResult<()>;
}
