//! Core domain types, traits, lock-free playback clock, and protocol contracts
//! shared across all `veela` crates.

pub mod clock;
pub mod commands;
pub mod error;
pub mod hooks;
pub mod ids;
pub mod media;
pub mod profiles;
pub mod props;
pub mod protocol;
pub mod settings;
pub mod state;

pub use clock::MasterClock;
pub use commands::{CommandRegistry, CommandSpec, InputContext, KeyBinding, KeyBindingMap};
pub use error::{RvError, RvResult};
pub use hooks::{HookContext, HookKind, HookRunner};
pub use ids::{MediaId, SeekEpoch, TrackId};
pub use media::{
    AudioTrackInfo, ChapterInfo, ColorMetadata, ColorPrimaries, ColorRange, ColorTransfer,
    ContainerInfo, HwAccelKind, MediaProbeResult, MediaSource, SubtitleFormat, SubtitleTrackInfo,
    TrackInfo, VideoTrackInfo,
};
pub use profiles::{AutoProfile, eval_condition, matching_profiles};
pub use props::{PropertyStore, PropertyValue, ThrottlePolicy};
pub use protocol::{MediaEngine, PlaybackCommand, PlaybackEvent, VideoPresenter};
pub use settings::{AppSettings, ResumeMode};
pub use state::{AbLoop, NerdStats, PlaybackSnapshot, PlaybackState, PresentationMode, SeekMode};
