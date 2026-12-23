//! UI state and view-models decoupled from platform graphics and media backends.
//!
//! GPUI (`0.3.x`) views bind directly onto these models once `libvulkan-dev` and
//! native window features are enabled in Phase 1.

pub mod command_palette;
pub mod hud;
pub mod inspector;

pub use command_palette::{CommandAction, CommandPalette, ScoredCommand};
pub use hud::{HudModel, format_timecode};
pub use inspector::format_nerd_stats;
