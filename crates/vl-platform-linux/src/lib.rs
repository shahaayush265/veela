//! Linux platform integrations: single-instance Unix socket IPC, MPRIS2 desktop media
//! controls, Wayland detection, and VA-API render node discovery.

pub mod ipc;

#[cfg(feature = "mpris2")]
pub mod inhibit;

#[cfg(feature = "mpris2")]
pub mod mpris;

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
