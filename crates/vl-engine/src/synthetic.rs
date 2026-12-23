use std::time::Instant;
use vl_core::{
    AudioTrackInfo, ChapterInfo, ColorMetadata, ColorPrimaries, ColorRange, ColorTransfer,
    ContainerInfo, HwAccelKind, MediaEngine, MediaProbeResult, MediaSource, NerdStats,
    PresentationMode, RvResult, SeekEpoch, SeekMode, TrackId, VideoTrackInfo,
};

/// Lightweight headless `MediaEngine` used for Phase 0 smoke checks and coordinator tests.
#[derive(Debug)]
pub struct SyntheticEngine {
    duration_us: i64,
    position_us: i64,
    playing: bool,
    last_tick: Instant,
    speed: f64,
    volume: f32,
    muted: bool,
    frame_step_us: i64,
}

impl SyntheticEngine {
    /// Creates a synthetic 4K60 HDR10 stream with the given duration in microseconds.
    pub fn new(duration_us: i64) -> Self {
        Self {
            duration_us: duration_us.max(1_000_000),
            position_us: 0,
            playing: false,
            last_tick: Instant::now(),
            speed: 1.0,
            volume: 1.0,
            muted: false,
            frame_step_us: 16_667,
        }
    }
}

impl MediaEngine for SyntheticEngine {
    fn name(&self) -> &'static str {
        "synthetic-phase0"
    }

    fn open(&mut self, source: &MediaSource) -> RvResult<MediaProbeResult> {
        self.position_us = 0;
        self.playing = false;
        self.last_tick = Instant::now();
        Ok(MediaProbeResult {
            source: source.clone(),
            container: ContainerInfo {
                format_name: "matroska,webm".into(),
                title: Some("Synthetic Test Stream".into()),
                duration_us: Some(self.duration_us),
                bitrate_bps: Some(18_500_000),
                seekable: true,
            },
            video_tracks: vec![VideoTrackInfo {
                id: TrackId(0),
                codec: "hevc".into(),
                width: 3840,
                height: 2160,
                fps_num: 60,
                fps_den: 1,
                color: ColorMetadata {
                    primaries: ColorPrimaries::Bt2020,
                    transfer: ColorTransfer::PqHdr10,
                    range: ColorRange::Limited,
                    bit_depth: 10,
                    max_cll_nits: Some(1000.0),
                    max_fall_nits: Some(400.0),
                },
                language: Some("und".into()),
                title: Some("Main 4K60 HDR10".into()),
                default: true,
            }],
            audio_tracks: vec![AudioTrackInfo {
                id: TrackId(1),
                codec: "opus".into(),
                sample_rate_hz: 48_000,
                channels: 2,
                channel_layout: "stereo".into(),
                language: Some("en".into()),
                title: Some("Stereo Opus".into()),
                default: true,
            }],
            subtitle_tracks: Vec::new(),
            chapters: vec![ChapterInfo {
                index: 0,
                title: "Opening".into(),
                start_us: 0,
                end_us: self.duration_us / 2,
            }],
        })
    }

    fn play(&mut self) -> RvResult<()> {
        self.playing = true;
        self.last_tick = Instant::now();
        Ok(())
    }

    fn pause(&mut self) -> RvResult<()> {
        let _ = self.poll_position_us();
        self.playing = false;
        Ok(())
    }

    fn stop(&mut self) -> RvResult<()> {
        self.playing = false;
        self.position_us = 0;
        Ok(())
    }

    fn seek(&mut self, _epoch: SeekEpoch, target_us: i64, _mode: SeekMode) -> RvResult<i64> {
        self.position_us = target_us.clamp(0, self.duration_us);
        self.last_tick = Instant::now();
        Ok(self.position_us)
    }

    fn step_frame(&mut self, _epoch: SeekEpoch, forward: bool) -> RvResult<i64> {
        self.playing = false;
        let delta = if forward {
            self.frame_step_us
        } else {
            -self.frame_step_us
        };
        self.position_us = (self.position_us + delta).clamp(0, self.duration_us);
        Ok(self.position_us)
    }

    fn poll_position_us(&mut self) -> Option<i64> {
        if !self.playing {
            return None;
        }
        let now = Instant::now();
        let elapsed_us = now.duration_since(self.last_tick).as_micros() as f64;
        self.last_tick = now;
        let advance = (elapsed_us * self.speed).round() as i64;
        self.position_us = (self.position_us + advance).min(self.duration_us);
        Some(self.position_us)
    }

    fn set_audio_track(&mut self, _track: Option<TrackId>) -> RvResult<()> {
        Ok(())
    }

    fn set_subtitle_track(&mut self, _track: Option<TrackId>, _secondary: bool) -> RvResult<()> {
        Ok(())
    }

    fn set_speed(&mut self, speed: f64) -> RvResult<()> {
        self.speed = speed.clamp(0.1, 16.0);
        Ok(())
    }

    fn set_volume(&mut self, volume: f32, muted: bool) -> RvResult<()> {
        self.volume = volume.clamp(0.0, 2.0);
        self.muted = muted;
        Ok(())
    }

    fn stats(&self) -> NerdStats {
        NerdStats {
            video_codec: "hevc".into(),
            audio_codec: "opus".into(),
            resolution: (3840, 2160),
            fps: 60.0,
            hw_accel: HwAccelKind::Auto,
            zero_copy_active: false,
            presenter_mode: PresentationMode::SoftwareFallback,
            hdr_active: true,
            av_drift_ms: 0.0,
            dropped_frames: 0,
            cache_bytes: 0,
            bitrate_bps: 18_500_000,
        }
    }
}
