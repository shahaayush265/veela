//! Theme loader, WCAG contrast checker, and built-in palette registry for `veela`.
//!
//! Mirrors RustyFiles' `theme.toml` + `icons/` override directory model so users can
//! customize every token and hot-reload themes without recompiling.

pub mod color;
pub mod theme;

pub use color::Rgba;
pub use theme::{
    ContrastWarning, Theme, ThemeAppearance, ThemeColors, ThemeError, ThemeMetrics, ThemeRegistry,
};
