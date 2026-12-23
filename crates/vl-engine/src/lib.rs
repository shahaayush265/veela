//! Playback coordinator thread, bounded command/event channels, `seek_epoch` fencing,
//! and a headless `SyntheticEngine` for Phase 0 verification.

pub mod coordinator;
pub mod synthetic;

pub use coordinator::{CoordinatorConfig, PlaybackCoordinator, PlaybackHandle};
pub use synthetic::SyntheticEngine;
