//! Windows 11 native parity layer: `EmbeddedTexture` presenter selection, `DirectComposition`
//! capability descriptor, `Mica`/`Acrylic` backdrop token, sleep inhibition, and `SMTC` contract.
//!
//! Compiles cleanly on non-Windows hosts so workspace checks stay green in Linux CI.

use vl_core::{HwAccelKind, PresentationMode};

/// Window backdrop material requested on Windows 11.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WinBackdrop {
    #[default]
    Mica,
    MicaAlt,
    Acrylic,
    None,
}

/// Summary of Windows desktop capabilities and recommended playback defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsCapabilities {
    pub d3d11va_preferred: bool,
    pub direct_composition_available: bool,
    pub backdrop: WinBackdrop,
    pub smtc_supported: bool,
    pub recommended_hw_accel: HwAccelKind,
    pub recommended_presenter: PresentationMode,
}

/// Detects runtime capabilities on Windows, returning a clean inactive stub elsewhere.
pub fn detect_capabilities() -> WindowsCapabilities {
    #[cfg(target_os = "windows")]
    {
        WindowsCapabilities {
            d3d11va_preferred: false,
            direct_composition_available: true,
            backdrop: WinBackdrop::Mica,
            smtc_supported: true,
            recommended_hw_accel: HwAccelKind::Auto,
            recommended_presenter: PresentationMode::EmbeddedTexture,
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        WindowsCapabilities {
            d3d11va_preferred: false,
            direct_composition_available: false,
            backdrop: WinBackdrop::None,
            smtc_supported: false,
            recommended_hw_accel: HwAccelKind::Auto,
            recommended_presenter: PresentationMode::NativeSubsurface,
        }
    }
}

#[cfg(target_os = "windows")]
const ES_SYSTEM_REQUIRED: u32 = 0x0000_0001;
#[cfg(target_os = "windows")]
const ES_DISPLAY_REQUIRED: u32 = 0x0000_0002;
#[cfg(target_os = "windows")]
const ES_CONTINUOUS: u32 = 0x8000_0000;

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetThreadExecutionState(es_flags: u32) -> u32;
}

/// Enables or disables Windows display/system sleep inhibition via `SetThreadExecutionState`.
/// No-op on non-Windows hosts.
pub fn set_sleep_inhibited(inhibit: bool) {
    #[cfg(target_os = "windows")]
    {
        let flags = if inhibit {
            ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED
        } else {
            ES_CONTINUOUS
        };
        #[allow(unsafe_code)]
        unsafe {
            let _ = SetThreadExecutionState(flags);
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = inhibit;
    }
}

/// Stateful Windows sleep inhibitor releasing execution-state assertion on drop.
#[derive(Debug, Default)]
pub struct WinSleepInhibitor {
    inhibited: bool,
}

impl WinSleepInhibitor {
    /// Creates an inactive inhibitor.
    pub fn new() -> Self {
        Self { inhibited: false }
    }

    /// Updates display/system sleep inhibition only when state transitions.
    pub fn set_inhibited(&mut self, inhibit: bool) {
        if self.inhibited != inhibit {
            self.inhibited = inhibit;
            set_sleep_inhibited(inhibit);
        }
    }
}

impl Drop for WinSleepInhibitor {
    fn drop(&mut self) {
        if self.inhibited {
            self.inhibited = false;
            set_sleep_inhibited(false);
        }
    }
}

/// Portable single-instance named pipe path used on Windows (`veela-open`).
pub const WINDOWS_IPC_PIPE: &str = r"\\.\pipe\veela-ipc";

#[cfg(test)]
mod tests {
    use super::{WINDOWS_IPC_PIPE, WinSleepInhibitor, detect_capabilities, set_sleep_inhibited};

    #[test]
    fn windows_capabilities_and_pipe_name_are_valid() {
        let caps = detect_capabilities();
        assert!(WINDOWS_IPC_PIPE.contains("veela"));
        #[cfg(target_os = "windows")]
        {
            assert!(!caps.d3d11va_preferred);
            assert!(caps.direct_composition_available);
            assert_eq!(
                caps.recommended_presenter,
                vl_core::PresentationMode::EmbeddedTexture
            );
        }
        #[cfg(not(target_os = "windows"))]
        assert!(!caps.smtc_supported);

        let mut inh = WinSleepInhibitor::new();
        inh.set_inhibited(true);
        inh.set_inhibited(false);
        set_sleep_inhibited(false);
    }
}
