use crate::color::Rgba;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;

const BUILTIN_GRAPHITE: &str = include_str!("../../../themes/graphite/theme.toml");
const BUILTIN_PORCELAIN: &str = include_str!("../../../themes/porcelain/theme.toml");
const BUILTIN_OLED: &str = include_str!("../../../themes/oled/theme.toml");
const BUILTIN_NORD: &str = include_str!("../../../themes/nord/theme.toml");
const BUILTIN_WARM_STUDIO: &str = include_str!("../../../themes/warm-studio/theme.toml");
const BUILTIN_RUSTY: &str = include_str!("../../../themes/rusty/theme.toml");

/// Errors produced when loading or parsing themes.
#[derive(Debug, Error)]
pub enum ThemeError {
    #[error("failed to parse theme TOML: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("I/O error reading theme: {0}")]
    Io(#[from] std::io::Error),
}

/// Dark vs light appearance hint for native window materials.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeAppearance {
    Dark,
    Light,
}

/// Semantic color token set for `veela` chrome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeColors {
    pub window_bg: Rgba,
    pub surface_bg: Rgba,
    pub surface_elevated: Rgba,
    pub glass_bg: Rgba,
    pub border_subtle: Rgba,
    pub border_strong: Rgba,
    pub text_primary: Rgba,
    pub text_secondary: Rgba,
    pub text_muted: Rgba,
    pub accent: Rgba,
    pub accent_hover: Rgba,
    pub accent_fg: Rgba,
    pub danger: Rgba,
    pub warning: Rgba,
    pub success: Rgba,
    pub scrim: Rgba,
}

/// Geometry and blur tokens shared across HUD controls.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThemeMetrics {
    pub radius_sm: f32,
    pub radius_md: f32,
    pub radius_lg: f32,
    pub radius_pill: f32,
    pub hud_blur: f32,
    pub border_width: f32,
}

/// Complete theme definition loaded from `theme.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Theme {
    pub name: String,
    pub appearance: ThemeAppearance,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub description: String,
    pub colors: ThemeColors,
    pub metrics: ThemeMetrics,
    /// Optional icon overrides discovered in an adjacent `icons/` directory.
    #[serde(skip)]
    pub icon_overrides: HashMap<String, PathBuf>,
}

/// Actionable WCAG contrast diagnostic for a color pair.
#[derive(Debug, Clone, PartialEq)]
pub struct ContrastWarning {
    pub pair: &'static str,
    pub ratio: f64,
    pub required: f64,
}

impl Theme {
    /// Parses a theme manifest from TOML text.
    pub fn from_toml_str(src: &str) -> Result<Self, ThemeError> {
        Ok(toml::from_str(src)?)
    }

    /// Loads a theme directory containing `theme.toml` and optional `icons/*.svg`.
    pub fn load_dir(dir: &Path) -> Result<Self, ThemeError> {
        let manifest = fs::read_to_string(dir.join("theme.toml"))?;
        let mut theme = Self::from_toml_str(&manifest)?;
        let icons_dir = dir.join("icons");
        if icons_dir.is_dir() {
            for entry in fs::read_dir(icons_dir)? {
                let entry = entry?;
                let path = entry.path();
                if path.is_file()
                    && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
                {
                    theme.icon_overrides.insert(stem.to_string(), path);
                }
            }
        }
        Ok(theme)
    }

    /// Returns a normalized lowercase key for lookups (`"Warm Studio"` -> `"warm-studio"`).
    pub fn id(&self) -> String {
        self.name.trim().to_ascii_lowercase().replace(' ', "-")
    }

    /// Checks critical UI foreground/background pairs against WCAG AA (`4.5:1` normal text).
    pub fn validate_contrast(&self) -> Vec<ContrastWarning> {
        let c = &self.colors;
        let glass_over_win = c.glass_bg.over(c.window_bg);
        let pairs: [(&'static str, Rgba, Rgba, f64); 5] = [
            (
                "text_primary on window_bg",
                c.text_primary,
                c.window_bg,
                4.5,
            ),
            (
                "text_primary on surface_bg",
                c.text_primary,
                c.surface_bg,
                4.5,
            ),
            (
                "text_primary on glass_bg",
                c.text_primary,
                glass_over_win,
                4.5,
            ),
            (
                "text_secondary on surface_bg",
                c.text_secondary,
                c.surface_bg,
                4.5,
            ),
            ("accent_fg on accent", c.accent_fg, c.accent, 4.5),
        ];
        pairs
            .into_iter()
            .filter_map(|(pair, fg, bg, required)| {
                let ratio = fg.contrast_ratio(bg);
                if ratio < required {
                    Some(ContrastWarning {
                        pair,
                        ratio,
                        required,
                    })
                } else {
                    None
                }
            })
            .collect()
    }
}

/// Registry containing embedded built-in themes plus optional user overrides.
#[derive(Debug, Clone)]
pub struct ThemeRegistry {
    themes: HashMap<String, Theme>,
}

impl ThemeRegistry {
    /// Creates a registry preloaded with all 5 built-in themes with zero disk I/O.
    pub fn with_builtins() -> Result<Self, ThemeError> {
        let mut themes = HashMap::new();
        for src in [
            BUILTIN_GRAPHITE,
            BUILTIN_PORCELAIN,
            BUILTIN_OLED,
            BUILTIN_NORD,
            BUILTIN_WARM_STUDIO,
            BUILTIN_RUSTY,
        ] {
            let theme = Theme::from_toml_str(src)?;
            themes.insert(theme.id(), theme);
        }
        Ok(Self { themes })
    }

    /// Scans a user themes directory, allowing user folders to add or override themes.
    pub fn load_user_dir(&mut self, root: &Path) -> Result<usize, ThemeError> {
        if !root.is_dir() {
            return Ok(0);
        }
        let mut loaded = 0;
        for entry in fs::read_dir(root)? {
            let path = entry?.path();
            if path.is_dir() && path.join("theme.toml").is_file() {
                let theme = Theme::load_dir(&path)?;
                self.themes.insert(theme.id(), theme);
                loaded += 1;
            }
        }
        Ok(loaded)
    }

    /// Looks up a theme by normalized id (falls back to `None`).
    pub fn get(&self, id: &str) -> Option<&Theme> {
        let key = id.trim().to_ascii_lowercase().replace(' ', "-");
        self.themes.get(&key)
    }

    /// Lists all registered themes sorted alphabetically by name.
    pub fn list(&self) -> Vec<&Theme> {
        let mut items: Vec<&Theme> = self.themes.values().collect();
        items.sort_by(|a, b| a.name.cmp(&b.name));
        items
    }

    /// Returns the default user themes directory (`$XDG_CONFIG_HOME/veela/themes`,
    /// `$HOME/.config/veela/themes`, or `%APPDATA%\veela\themes` / `%USERPROFILE%\.config\veela\themes`).
    pub fn user_themes_dir() -> Option<PathBuf> {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(xdg).join("veela").join("themes"));
        }
        #[cfg(target_os = "windows")]
        if let Some(appdata) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(appdata).join("veela").join("themes"));
        }
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(home).join(".config/veela/themes"));
        }
        if let Some(appdata) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(appdata).join("veela").join("themes"));
        }
        std::env::var_os("USERPROFILE")
            .filter(|v| !v.is_empty())
            .map(|h| PathBuf::from(h).join(".config/veela/themes"))
    }

    /// Reloads built-ins plus any user themes in `user_themes_dir()` (supports hot-reload).
    pub fn reload(&mut self) -> Result<usize, ThemeError> {
        *self = Self::with_builtins()?;
        if let Some(dir) = Self::user_themes_dir() {
            return self.load_user_dir(&dir);
        }
        Ok(0)
    }
}

#[cfg(test)]
mod tests {
    use super::ThemeRegistry;

    #[test]
    fn all_builtin_themes_parse_and_meet_wcag_aa() {
        let registry = ThemeRegistry::with_builtins().expect("builtins must parse");
        assert_eq!(registry.list().len(), 6);
        for theme in registry.list() {
            let warnings = theme.validate_contrast();
            assert!(
                warnings.is_empty(),
                "theme '{}' failed WCAG AA: {:?}",
                theme.name,
                warnings
            );
        }
    }
}
