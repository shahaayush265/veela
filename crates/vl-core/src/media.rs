use crate::ids::TrackId;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::PathBuf;

/// Input media location supported across local files, streams, and virtual archives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MediaSource {
    /// Local filesystem path.
    LocalFile(PathBuf),
    /// Network stream URI (HTTP/S, HLS, DASH, RTSP, RTMP, SRT, SMB, SFTP, WebDAV).
    NetworkUrl(String),
    /// Entry inside a compressed or ISO archive streamed without pre-extraction.
    ArchiveEntry {
        archive_path: PathBuf,
        inner_path: String,
    },
}

impl fmt::Display for MediaSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LocalFile(p) => write!(f, "{}", p.display()),
            Self::NetworkUrl(u) => write!(f, "{u}"),
            Self::ArchiveEntry {
                archive_path,
                inner_path,
            } => write!(f, "{}!/{}", archive_path.display(), inner_path),
        }
    }
}

/// Hardware video decoding backends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum HwAccelKind {
    #[default]
    Auto,
    Software,
    Vaapi,
    Nvdec,
    Qsv,
    V4l2Request,
    D3d11va,
}

/// Color primaries metadata passed to `libplacebo`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ColorPrimaries {
    #[default]
    Unknown,
    Bt601,
    Bt709,
    Bt2020,
    DisplayP3,
}

/// Transfer characteristic (EOTF) used for HDR vs SDR detection and tone-mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ColorTransfer {
    #[default]
    Unknown,
    Bt709,
    Srgb,
    PqHdr10,
    Hlg,
}

/// Signal range metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ColorRange {
    #[default]
    Unknown,
    Limited,
    Full,
}

/// Full color metadata attached to decoded frames and tracks.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub struct ColorMetadata {
    pub primaries: ColorPrimaries,
    pub transfer: ColorTransfer,
    pub range: ColorRange,
    pub bit_depth: u8,
    pub max_cll_nits: Option<f32>,
    pub max_fall_nits: Option<f32>,
}

impl ColorMetadata {
    /// Returns true if the stream uses an HDR transfer curve (PQ or HLG).
    pub fn is_hdr(&self) -> bool {
        matches!(self.transfer, ColorTransfer::PqHdr10 | ColorTransfer::Hlg)
    }
}

/// Subtitle stream encoding format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SubtitleFormat {
    Ass,
    Ssa,
    Srt,
    WebVtt,
    Ttml,
    PgsBitmap,
    VobSubBitmap,
    DvbBitmap,
}

/// Container-level summary produced during probe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerInfo {
    pub format_name: String,
    pub title: Option<String>,
    pub duration_us: Option<i64>,
    pub bitrate_bps: Option<u64>,
    pub seekable: bool,
}

/// Video stream metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VideoTrackInfo {
    pub id: TrackId,
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub fps_num: u32,
    pub fps_den: u32,
    pub color: ColorMetadata,
    pub language: Option<String>,
    pub title: Option<String>,
    pub default: bool,
}

/// Audio stream metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioTrackInfo {
    pub id: TrackId,
    pub codec: String,
    pub sample_rate_hz: u32,
    pub channels: u16,
    pub channel_layout: String,
    pub language: Option<String>,
    pub title: Option<String>,
    pub default: bool,
}

/// Subtitle stream metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubtitleTrackInfo {
    pub id: TrackId,
    pub format: SubtitleFormat,
    pub language: Option<String>,
    pub title: Option<String>,
    pub forced: bool,
    pub default: bool,
    pub external_path: Option<PathBuf>,
}

/// Unified track descriptor for lists and Command Palette selection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum TrackInfo {
    Video(VideoTrackInfo),
    Audio(AudioTrackInfo),
    Subtitle(SubtitleTrackInfo),
}

/// Chapter marker inside a media container.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChapterInfo {
    pub index: u32,
    pub title: String,
    pub start_us: i64,
    pub end_us: i64,
}

/// Complete probe snapshot emitted when opening a media item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaProbeResult {
    pub source: MediaSource,
    pub container: ContainerInfo,
    pub video_tracks: Vec<VideoTrackInfo>,
    pub audio_tracks: Vec<AudioTrackInfo>,
    pub subtitle_tracks: Vec<SubtitleTrackInfo>,
    pub chapters: Vec<ChapterInfo>,
}
