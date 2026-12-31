use crate::media::HwAccelKind;
use crate::state::PresentationMode;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Behavior when reopening a file with saved resume progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ResumeMode {
    /// Play cleanly and show a non-intrusive floating Resume pill (default).
    #[default]
    Ask,
    /// Automatically jump to the saved position on open.
    Auto,
    /// Never prompt or auto-resume.
    Off,
}

impl ResumeMode {
    pub const ALL: [Self; 3] = [Self::Ask, Self::Auto, Self::Off];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Ask => "Ask (Pill)",
            Self::Auto => "Auto-Resume",
            Self::Off => "Off",
        }
    }

    pub const fn next(self) -> Self {
        match self {
            Self::Ask => Self::Auto,
            Self::Auto => Self::Off,
            Self::Off => Self::Ask,
        }
    }
}

fn default_true() -> bool {
    true
}

/// Persistent user configuration stored as TOML (`~/.config/veela/config.toml`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub theme: String,
    #[serde(default = "default_true")]
    pub first_run_complete: bool,
    pub hw_accel: HwAccelKind,
    pub presenter_mode: PresentationMode,
    pub default_volume: f32,
    pub muted: bool,
    pub seek_step_secs: u32,
    pub hud_auto_hide_ms: u64,
    pub resume_enabled: bool,
    pub resume_mode: ResumeMode,
    pub remember_track_langs: bool,
    pub preferred_audio_langs: Vec<String>,
    pub preferred_sub_langs: Vec<String>,
    pub auto_load_next_sibling: bool,
    pub inhibit_sleep: bool,
    pub acrylic_blur: bool,
    pub hotkey_preset: String,
    pub eq_custom_gains_db: [f32; 18],
    pub hdr_subtitle_dim_nits: u16,
    pub local_cache_mb: u32,
    pub network_cache_mb: u32,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            theme: "graphite".to_string(),
            first_run_complete: false,
            hw_accel: HwAccelKind::Auto,
            presenter_mode: PresentationMode::NativeSubsurface,
            default_volume: 1.0,
            muted: false,
            seek_step_secs: 5,
            hud_auto_hide_ms: 2_200,
            resume_enabled: true,
            resume_mode: ResumeMode::Ask,
            remember_track_langs: true,
            preferred_audio_langs: Vec::new(),
            preferred_sub_langs: Vec::new(),
            auto_load_next_sibling: true,
            inhibit_sleep: true,
            acrylic_blur: true,
            hotkey_preset: "vlc".to_string(),
            eq_custom_gains_db: [0.0; 18],
            hdr_subtitle_dim_nits: 203,
            local_cache_mb: 64,
            network_cache_mb: 256,
        }
    }
}

impl AppSettings {
    /// Default config path (`$XDG_CONFIG_HOME/veela/config.toml`, `$HOME/.config/veela/config.toml`,
    /// or `%APPDATA%\veela\config.toml` / `%USERPROFILE%\.config\veela\config.toml` on Windows).
    pub fn default_config_path() -> Option<PathBuf> {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(xdg).join("veela").join("config.toml"));
        }
        #[cfg(target_os = "windows")]
        if let Some(appdata) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(appdata).join("veela").join("config.toml"));
        }
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(home).join(".config/veela/config.toml"));
        }
        if let Some(appdata) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(appdata).join("veela").join("config.toml"));
        }
        std::env::var_os("USERPROFILE")
            .filter(|v| !v.is_empty())
            .map(|h| PathBuf::from(h).join(".config/veela/config.toml"))
    }

    /// Loads settings from `path`, returning defaults cleanly if missing or invalid.
    /// Existing config files written before `first_run_complete` existed are treated as completed.
    pub fn load_from(path: &Path) -> Self {
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        toml::from_str(&raw).unwrap_or_else(|_| Self {
            first_run_complete: true,
            ..Self::default()
        })
    }

    /// Atomically persists settings as TOML to `path`.
    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let body = toml::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, body)?;
        std::fs::rename(tmp, path)
    }

    /// Records a user-chosen audio language at highest priority (deduplicated, max 5 entries).
    pub fn remember_audio_lang(&mut self, lang: &str) {
        remember_lang(&mut self.preferred_audio_langs, lang);
    }

    /// Records a user-chosen subtitle language at highest priority (deduplicated, max 5 entries).
    pub fn remember_sub_lang(&mut self, lang: &str) {
        remember_lang(&mut self.preferred_sub_langs, lang);
    }

    /// Canonicalizes ISO-639-1 / ISO-639-2 language codes so `en` matches `eng`, `ja` matches `jpn`, etc.
    pub fn canonical_lang(raw: &str) -> String {
        let l = raw.trim().to_ascii_lowercase();
        let code = l.split(['-', '_']).next().unwrap_or(l.as_str());
        match code {
            "en" | "eng" => "eng",
            "ja" | "jpn" => "jpn",
            "es" | "spa" => "spa",
            "fr" | "fra" | "fre" => "fra",
            "de" | "deu" | "ger" => "deu",
            "hi" | "hin" => "hin",
            "zh" | "zho" | "chi" => "zho",
            "ko" | "kor" => "kor",
            "it" | "ita" => "ita",
            "pt" | "por" => "por",
            "ru" | "rus" => "rus",
            "ar" | "ara" => "ara",
            "nl" | "nld" | "dut" => "nld",
            "pl" | "pol" => "pol",
            "sv" | "swe" => "swe",
            "tr" | "tur" => "tur",
            other => other,
        }
        .to_string()
    }

    /// Returns the index of the best track matching `preferred` languages (if any).
    pub fn pick_preferred_track_index(
        preferred: &[String],
        track_langs: &[Option<&str>],
    ) -> Option<usize> {
        for pref in preferred {
            let want = Self::canonical_lang(pref);
            if want.is_empty() || want == "und" {
                continue;
            }
            if let Some(idx) = track_langs
                .iter()
                .position(|tl| tl.is_some_and(|l| Self::canonical_lang(l) == want))
            {
                return Some(idx);
            }
        }
        None
    }
}

fn remember_lang(list: &mut Vec<String>, raw: &str) {
    let canon = AppSettings::canonical_lang(raw);
    if canon.is_empty() || canon == "und" {
        return;
    }
    list.retain(|l| AppSettings::canonical_lang(l) != canon);
    list.insert(0, canon);
    list.truncate(5);
}

#[cfg(test)]
mod tests {
    use super::{AppSettings, ResumeMode};

    #[test]
    fn settings_roundtrip_and_language_preference_matching() {
        let mut s = AppSettings::default();
        assert_eq!(s.resume_mode, ResumeMode::Ask);
        s.remember_audio_lang("ja");
        s.remember_audio_lang("en-US");
        s.remember_audio_lang("jpn");
        assert_eq!(s.preferred_audio_langs, vec!["jpn", "eng"]);

        let idx = AppSettings::pick_preferred_track_index(
            &s.preferred_audio_langs,
            &[Some("eng"), Some("ja"), Some("fra")],
        );
        assert_eq!(idx, Some(1));

        s.default_volume = 0.72;
        s.muted = true;
        let tmp =
            std::env::temp_dir().join(format!("vl-settings-test-{}.toml", std::process::id()));
        s.save_to(&tmp).unwrap();
        let loaded = AppSettings::load_from(&tmp);
        let _ = std::fs::remove_file(&tmp);
        assert_eq!(loaded, s);
        assert!((loaded.default_volume - 0.72).abs() < f32::EPSILON);
        assert!(loaded.muted);
    }
}
