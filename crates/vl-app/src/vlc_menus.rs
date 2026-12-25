//! Shared enum definitions for the VLC-style frosted top menu bar, modals, and playlist modes.

/// Top menu bar categories matching VLC's complete control surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TopMenu {
    Media,
    Playback,
    Audio,
    Video,
    Subtitle,
    Tools,
    View,
    Help,
}

impl TopMenu {
    pub const ALL: [Self; 8] = [
        Self::Media,
        Self::Playback,
        Self::Audio,
        Self::Video,
        Self::Subtitle,
        Self::Tools,
        Self::View,
        Self::Help,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Media => "Media",
            Self::Playback => "Playback",
            Self::Audio => "Audio",
            Self::Video => "Video",
            Self::Subtitle => "Subtitle",
            Self::Tools => "Tools",
            Self::View => "View",
            Self::Help => "Help",
        }
    }
}

/// Active VLC-style modal dialog layered cleanly above the video viewport.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModalKind {
    NetworkStream,
    JumpToTime,
    MediaInfo,
    OnlineSubtitles,
    Effects,
    ConvertSave,
    Preferences,
    Shortcuts,
    About,
}

/// Tab inside the unified Preferences modal (`Ctrl+,`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PrefsTab {
    #[default]
    General,
    Playback,
    Subtitles,
    Audio,
    Hotkeys,
}

/// Playlist repeat mode (`Off` -> `All` -> `One`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RepeatMode {
    #[default]
    Off,
    All,
    One,
}

impl RepeatMode {
    pub const fn next(self) -> Self {
        match self {
            Self::Off => Self::All,
            Self::All => Self::One,
            Self::One => Self::Off,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "↻ Off",
            Self::All => "↻ All",
            Self::One => "↻ 1",
        }
    }
}

/// Tab inside the VLC-style Effects & Filters / Track Sync modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EffectsTab {
    #[default]
    Audio,
    Video,
    Sync,
}
