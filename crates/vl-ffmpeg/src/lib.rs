//! FFmpeg (`libavformat`/`libavcodec`/`libavutil`/`libswresample`) backend implementing
//! `vl-core::MediaEngine` with bounded queues, `seek_epoch` fencing, and `AVIOInterruptCB`.

#[cfg(feature = "ffmpeg-native")]
pub mod convert;
#[cfg(feature = "ffmpeg-native")]
pub mod engine;
#[cfg(feature = "ffmpeg-native")]
pub mod hwdec;
#[cfg(feature = "ffmpeg-native")]
pub mod thumb;
#[cfg(feature = "ffmpeg-native")]
pub mod waveform;

#[cfg(feature = "ffmpeg-native")]
pub use convert::VideoFrameConverter;
#[cfg(feature = "ffmpeg-native")]
pub use engine::{FfmpegEngine, LiveSubEvent, RawVideoFrame};
#[cfg(feature = "ffmpeg-native")]
pub use thumb::{ThumbnailExtractor, ThumbnailFrame};
#[cfg(feature = "ffmpeg-native")]
pub use waveform::extract_waveform_peaks;

use vl_core::{HwAccelKind, RvError, RvResult};

/// Runtime configuration passed when creating the FFmpeg backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FfmpegConfig {
    pub hw_accel: HwAccelKind,
    pub local_cache_mb: u32,
    pub network_cache_mb: u32,
    pub io_timeout_ms: u64,
}

impl Default for FfmpegConfig {
    fn default() -> Self {
        Self {
            hw_accel: HwAccelKind::Auto,
            local_cache_mb: 64,
            network_cache_mb: 256,
            io_timeout_ms: 200,
        }
    }
}

/// Returns whether this build was compiled with native FFmpeg support.
pub const fn is_native_enabled() -> bool {
    cfg!(feature = "ffmpeg-native")
}

/// Probes backend availability cleanly without failing startup.
pub fn check_availability() -> RvResult<()> {
    if is_native_enabled() {
        Ok(())
    } else {
        Err(RvError::BackendUnavailable {
            backend: "vl-ffmpeg",
            reason: "compile with --features ffmpeg-native",
        })
    }
}
