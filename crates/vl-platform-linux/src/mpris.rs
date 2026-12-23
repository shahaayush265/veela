//! Real MPRIS2 D-Bus media controls (`org.mpris.MediaPlayer2`) via `zbus`.
//!
//! Enables hardware media keys, GNOME/KDE shell widgets, and lock-screen playback controls.

use crossbeam_channel::{Receiver, Sender, bounded};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use vl_core::{PlaybackCommand, PlaybackState, SeekMode};
use zbus::blocking::connection::Builder;
use zbus::interface;
use zbus::zvariant::{OwnedValue, Value};

/// Playlist navigation action sent from MPRIS2 media keys / desktop widgets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MprisNav {
    Next,
    Previous,
}

/// Shared snapshot read by D-Bus property getters without blocking the UI thread.
#[derive(Debug, Clone)]
pub struct MprisState {
    pub title: String,
    pub duration_us: i64,
    pub position_us: i64,
    pub volume: f64,
    pub playing: bool,
    pub paused: bool,
}

impl Default for MprisState {
    fn default() -> Self {
        Self {
            title: "veela".into(),
            duration_us: 0,
            position_us: 0,
            volume: 1.0,
            playing: false,
            paused: false,
        }
    }
}

/// Handle returned to `PlayerView` for updating MPRIS2 properties cheaply.
#[derive(Debug, Clone)]
pub struct MprisHandle {
    state: Arc<Mutex<MprisState>>,
}

impl MprisHandle {
    /// Updates the published MPRIS2 state snapshot without redundant String allocations.
    pub fn update(
        &self,
        state: PlaybackState,
        title: &str,
        position_us: i64,
        duration_us: Option<i64>,
        volume: f32,
    ) {
        if let Ok(mut s) = self.state.lock() {
            if s.title != title {
                s.title.clear();
                s.title.push_str(title);
            }
            s.position_us = position_us.max(0);
            s.duration_us = duration_us.unwrap_or(0).max(0);
            s.volume = f64::from(volume.clamp(0.0, 2.0));
            s.playing = state == PlaybackState::Playing;
            s.paused = state == PlaybackState::Paused;
        }
    }
}

struct MprisRoot;

#[interface(name = "org.mpris.MediaPlayer2")]
impl MprisRoot {
    fn raise(&self) {}
    fn quit(&self) {}

    #[zbus(property)]
    fn can_quit(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn can_raise(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn has_track_list(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn identity(&self) -> &str {
        "veela"
    }

    #[zbus(property)]
    fn desktop_entry(&self) -> &str {
        "veela"
    }

    #[zbus(property)]
    fn supported_uri_schemes(&self) -> Vec<String> {
        vec!["file".into(), "http".into(), "https".into()]
    }

    #[zbus(property)]
    fn supported_mime_types(&self) -> Vec<String> {
        vec![
            "video/x-matroska".into(),
            "video/mp4".into(),
            "video/webm".into(),
            "audio/flac".into(),
            "audio/mpeg".into(),
            "audio/ogg".into(),
        ]
    }
}

struct MprisPlayer {
    state: Arc<Mutex<MprisState>>,
    cmd_tx: Sender<PlaybackCommand>,
    nav_tx: Sender<MprisNav>,
}

#[interface(name = "org.mpris.MediaPlayer2.Player")]
impl MprisPlayer {
    fn next(&self) {
        let _ = self.nav_tx.try_send(MprisNav::Next);
    }
    fn previous(&self) {
        let _ = self.nav_tx.try_send(MprisNav::Previous);
    }

    fn pause(&self) {
        let _ = self.cmd_tx.try_send(PlaybackCommand::Pause);
    }

    fn play_pause(&self) {
        let _ = self.cmd_tx.try_send(PlaybackCommand::TogglePlayPause);
    }

    fn stop(&self) {
        let _ = self.cmd_tx.try_send(PlaybackCommand::Stop);
    }

    fn play(&self) {
        let _ = self.cmd_tx.try_send(PlaybackCommand::Play);
    }

    fn seek(&self, offset_us: i64) {
        let _ = self.cmd_tx.try_send(PlaybackCommand::SeekRelative {
            delta_us: offset_us,
            mode: SeekMode::Exact,
        });
    }

    fn set_position(&self, _track_id: zbus::zvariant::ObjectPath<'_>, position_us: i64) {
        let _ = self.cmd_tx.try_send(PlaybackCommand::SeekTo {
            target_us: position_us.max(0),
            mode: SeekMode::Exact,
        });
    }

    #[zbus(property)]
    fn playback_status(&self) -> String {
        let Ok(s) = self.state.lock() else {
            return "Stopped".into();
        };
        if s.playing {
            "Playing".into()
        } else if s.paused {
            "Paused".into()
        } else {
            "Stopped".into()
        }
    }

    #[zbus(property)]
    fn rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    fn volume(&self) -> f64 {
        self.state.lock().map(|s| s.volume).unwrap_or(1.0)
    }

    #[zbus(property)]
    fn set_volume(&self, volume: f64) {
        let _ = self
            .cmd_tx
            .try_send(PlaybackCommand::SetVolume(volume.clamp(0.0, 2.0) as f32));
    }

    #[zbus(property)]
    fn position(&self) -> i64 {
        self.state.lock().map(|s| s.position_us).unwrap_or(0)
    }

    #[zbus(property)]
    fn metadata(&self) -> HashMap<String, OwnedValue> {
        let mut map = HashMap::new();
        if let Ok(s) = self.state.lock() {
            if let Ok(v) = OwnedValue::try_from(Value::from(s.title.clone())) {
                map.insert("xesam:title".into(), v);
            }
            if s.duration_us > 0 {
                map.insert("mpris:length".into(), OwnedValue::from(s.duration_us));
            }
            if let Ok(path) = zbus::zvariant::ObjectPath::try_from("/org/veela/track/0") {
                map.insert("mpris:trackid".into(), OwnedValue::from(path));
            }
        }
        map
    }

    #[zbus(property)]
    fn can_go_next(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn can_go_previous(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn can_play(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn can_pause(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn can_seek(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn can_control(&self) -> bool {
        true
    }
}

/// Spawns the `org.mpris.MediaPlayer2.veela` D-Bus service on a dedicated background thread.
pub fn spawn_mpris(
    cmd_tx: Sender<PlaybackCommand>,
) -> (MprisHandle, Receiver<MprisNav>, Option<JoinHandle<()>>) {
    let (nav_tx, nav_rx) = bounded::<MprisNav>(16);
    let state = Arc::new(Mutex::new(MprisState::default()));
    let handle = MprisHandle {
        state: Arc::clone(&state),
    };
    let thread_state = Arc::clone(&state);
    let join = thread::Builder::new()
        .name("vl-mpris".into())
        .spawn(move || {
            let service_name = format!(
                "org.mpris.MediaPlayer2.veela.instance{}",
                std::process::id()
            );
            let conn = match Builder::session()
                .and_then(|b| b.name(service_name.as_str()))
                .and_then(|b| b.serve_at("/org/mpris/MediaPlayer2", MprisRoot))
                .and_then(|b| {
                    b.serve_at(
                        "/org/mpris/MediaPlayer2",
                        MprisPlayer {
                            state: thread_state,
                            cmd_tx,
                            nav_tx,
                        },
                    )
                })
                .and_then(|b| b.build())
            {
                Ok(c) => {
                    tracing::info!(bus_name = %service_name, "MPRIS2 media controls registered");
                    c
                }
                Err(err) => {
                    tracing::debug!(error = %err, "MPRIS2 unavailable on session bus");
                    return;
                }
            };
            // Keep connection alive for the process lifetime.
            loop {
                thread::sleep(std::time::Duration::from_secs(30));
                let _ = &conn;
            }
        })
        .ok();
    (handle, nav_rx, join)
}
