//! Linux platform integrations: single-instance Unix socket IPC, MPRIS2 desktop media
//! controls, Wayland detection, and VA-API render node discovery.

pub mod ipc;

#[cfg(feature = "mpris2")]
pub mod inhibit;

#[cfg(all(feature = "mpris2", target_os = "linux"))]
pub mod mpris;

#[cfg(all(feature = "mpris2", not(target_os = "linux")))]
pub mod mpris {
    //! No-op MPRIS2 stub on non-Linux platforms.

    use crossbeam_channel::{Receiver, Sender, bounded};
    use std::thread::JoinHandle;
    use vl_core::{PlaybackCommand, PlaybackState};

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum MprisNav {
        Next,
        Previous,
    }

    #[derive(Debug, Clone, Default)]
    pub struct MprisHandle;

    impl MprisHandle {
        pub fn update(
            &self,
            _state: PlaybackState,
            _title: &str,
            _position_us: i64,
            _duration_us: Option<i64>,
            _volume: f32,
        ) {
        }
    }

    pub fn spawn_mpris(
        _cmd_tx: Sender<PlaybackCommand>,
    ) -> (MprisHandle, Receiver<MprisNav>, Option<JoinHandle<()>>) {
        let (_tx, rx) = bounded::<MprisNav>(1);
        (MprisHandle, rx, None)
    }
}

/// Summary of detected Linux desktop capabilities.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinuxCapabilities {
    pub wayland_session: bool,
    pub x11_session: bool,
    pub drm_render_node_present: bool,
}

/// Detects active display server and GPU render node availability without blocking.
pub fn detect_capabilities() -> LinuxCapabilities {
    let wayland_session = std::env::var_os("WAYLAND_DISPLAY").is_some();
    let x11_session = std::env::var_os("DISPLAY").is_some();
    let drm_render_node_present = std::path::Path::new("/dev/dri/renderD128").exists();
    LinuxCapabilities {
        wayland_session,
        x11_session,
        drm_render_node_present,
    }
}
