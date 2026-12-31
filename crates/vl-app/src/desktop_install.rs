//! Native Linux desktop integration: installs `veela.desktop` + scalable icon and optionally
//! registers Veela as the default handler for video MIME types via `xdg-mime`.
//!
//! No-op on non-Linux platforms so Windows/macOS builds never attempt to spawn `xdg-mime`.

use std::path::PathBuf;
#[cfg(target_os = "linux")]
use std::process::{Command, Stdio};

#[cfg(target_os = "linux")]
const ICON_SVG: &[u8] = include_bytes!("../../../assets/veela.svg");

const VIDEO_MIMES: &[&str] = &[
    "video/mp4",
    "video/x-matroska",
    "video/webm",
    "video/quicktime",
    "video/x-msvideo",
    "video/mpeg",
    "video/mp2t",
    "video/x-flv",
    "video/ogg",
    "video/3gpp",
    "video/x-ms-wmv",
];

const AUDIO_MIMES: &[&str] = &[
    "audio/mpeg",
    "audio/flac",
    "audio/ogg",
    "audio/wav",
    "audio/mp4",
    "audio/x-matroska",
];

#[cfg(target_os = "linux")]
fn data_home() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
        return Some(PathBuf::from(xdg));
    }
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share"))
}

fn quote_exec_path(path: &str) -> String {
    if path.contains([' ', '\t', '"', '\\', '$', '`']) {
        let escaped = path.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{escaped}\"")
    } else {
        path.to_string()
    }
}

/// Builds the `.desktop` entry pointing `Exec=` to `exe_path`.
pub fn render_desktop_entry(exe_path: &str) -> String {
    let mut mimes = Vec::with_capacity(1 + VIDEO_MIMES.len() + AUDIO_MIMES.len());
    mimes.push("inode/directory");
    mimes.extend_from_slice(VIDEO_MIMES);
    mimes.extend_from_slice(AUDIO_MIMES);
    let mime_line = mimes.join(";");
    let exec_bin = quote_exec_path(exe_path);
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Veela\n\
         GenericName=Media Player\n\
         Comment=Fast, native GPU-accelerated media player\n\
         Exec={exec_bin} %U\n\
         Icon=veela\n\
         Terminal=false\n\
         Categories=AudioVideo;Video;Player;\n\
         MimeType={mime_line};\n\
         StartupWMClass=veela\n"
    )
}

/// Writes `veela.svg` and `veela.desktop` into the user's XDG data directory so Veela appears
/// natively in file explorers' "Open With" menus as a video player.
#[cfg(target_os = "linux")]
pub fn install_desktop_entry() -> Result<PathBuf, String> {
    let base = data_home().ok_or_else(|| "HOME / XDG_DATA_HOME not set".to_string())?;
    let icon_dir = base.join("icons/hicolor/scalable/apps");
    let app_dir = base.join("applications");
    std::fs::create_dir_all(&icon_dir).map_err(|e| format!("create icon dir: {e}"))?;
    std::fs::create_dir_all(&app_dir).map_err(|e| format!("create apps dir: {e}"))?;

    std::fs::write(icon_dir.join("veela.svg"), ICON_SVG).map_err(|e| format!("write icon: {e}"))?;

    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "veela".to_string());
    let desktop_path = app_dir.join("veela.desktop");
    std::fs::write(&desktop_path, render_desktop_entry(&exe))
        .map_err(|e| format!("write desktop entry: {e}"))?;

    let _ = Command::new("update-desktop-database")
        .arg(&app_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    Ok(desktop_path)
}

#[cfg(not(target_os = "linux"))]
pub fn install_desktop_entry() -> Result<PathBuf, String> {
    Err("Desktop entry installation is only supported on Linux.".to_string())
}

/// Installs the desktop entry and registers Veela as the default player for video MIME types.
#[cfg(target_os = "linux")]
pub fn set_as_default_video_player() -> Result<(), String> {
    install_desktop_entry()?;
    for mime in VIDEO_MIMES {
        let status = Command::new("xdg-mime")
            .args(["default", "veela.desktop", mime])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| format!("xdg-mime failed: {e}"))?;
        if !status.success() {
            return Err(format!("xdg-mime exited with {status} for {mime}"));
        }
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub fn set_as_default_video_player() -> Result<(), String> {
    Err("Default video player registration is only supported on Linux.".to_string())
}

/// Returns `true` if `veela.desktop` is currently registered as the default handler for `video/mp4`.
#[cfg(target_os = "linux")]
pub fn is_default_video_player() -> bool {
    Command::new("xdg-mime")
        .args(["query", "default", "video/mp4"])
        .output()
        .ok()
        .is_some_and(|out| String::from_utf8_lossy(&out.stdout).trim() == "veela.desktop")
}

#[cfg(not(target_os = "linux"))]
pub fn is_default_video_player() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::render_desktop_entry;

    #[test]
    fn desktop_entry_quotes_spaces_and_lists_video_mimes() {
        let entry = render_desktop_entry("/opt/My Apps/veela");
        assert!(entry.contains("Exec=\"/opt/My Apps/veela\" %U"));
        assert!(entry.contains("video/mp4"));
        assert!(entry.contains("video/x-matroska"));
        assert!(entry.contains("Icon=veela"));
        assert!(entry.contains("Categories=AudioVideo;Video;Player;"));
    }
}
