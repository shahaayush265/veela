//! Non-blocking native file/folder/subtitle pickers (`zenity` on Linux, native Windows
//! file/folder dialogs without console flash on Windows) plus timecode parsing.

use crossbeam_channel::Sender;
use std::path::PathBuf;
use std::process::Command;
use std::thread;

/// Result delivered back to the GPUI view from a background native dialog or job.
#[derive(Debug, Clone)]
pub enum DialogResult {
    OpenFiles(Vec<PathBuf>),
    AddPlaylistFiles(Vec<PathBuf>),
    OpenFolder(PathBuf),
    AddSubtitle(PathBuf),
    OpenArchive(PathBuf),
    ConvertOutput(PathBuf),
    ConvertFinished(Result<PathBuf, String>),
    SnapshotFinished(Result<PathBuf, String>),
    ClipFinished(Result<PathBuf, String>),
    FolderIndexed(Result<usize, String>),
}

#[cfg(target_os = "windows")]
fn run_windows_ps_dialog(script: &str) -> Option<String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let wrapped = format!(
        "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; \
         Add-Type -AssemblyName System.Windows.Forms; \
         {script}"
    );
    let out = Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-STA",
            "-Command",
            &wrapped,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    if text.trim().is_empty() {
        None
    } else {
        Some(text)
    }
}

/// Spawns a non-blocking native file picker on a background thread.
pub fn pick_open_files(tx: Sender<DialogResult>, add_to_playlist: bool) {
    thread::spawn(move || {
        #[cfg(target_os = "windows")]
        let paths: Vec<PathBuf> = run_windows_ps_dialog(
            "$d = New-Object System.Windows.Forms.OpenFileDialog; \
             $d.Title = 'Open Media — veela'; \
             $d.Multiselect = $true; \
             $d.Filter = 'Media Files|*.mkv;*.mp4;*.mov;*.avi;*.webm;*.flv;*.ts;*.m2ts;*.mp3;*.flac;*.wav;*.opus;*.ogg;*.m4a;*.aac|All Files|*.*'; \
             if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) { \
                 $d.FileNames | ForEach-Object { Write-Output $_ } \
             }",
        )
        .map(|raw| {
            raw.lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .collect()
        })
        .unwrap_or_default();

        #[cfg(not(target_os = "windows"))]
        let paths: Vec<PathBuf> = Command::new("zenity")
            .args([
                "--file-selection",
                "--multiple",
                "--separator=\n",
                "--title=Open Media — veela",
                "--file-filter=Media | *.mkv *.mp4 *.mov *.avi *.webm *.flv *.ts *.m2ts *.mp3 *.flac *.wav *.opus *.ogg *.m4a *.aac",
                "--file-filter=All files | *",
            ])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
                    .collect()
            })
            .unwrap_or_default();

        if !paths.is_empty() {
            let msg = if add_to_playlist {
                DialogResult::AddPlaylistFiles(paths)
            } else {
                DialogResult::OpenFiles(paths)
            };
            let _ = tx.try_send(msg);
        }
    });
}

/// Spawns a non-blocking folder picker (indexes into SQLite FTS5 library).
pub fn pick_folder(tx: Sender<DialogResult>) {
    thread::spawn(move || {
        #[cfg(target_os = "windows")]
        let selected: Option<PathBuf> = run_windows_ps_dialog(
            "$d = New-Object System.Windows.Forms.FolderBrowserDialog; \
             $d.Description = 'Open Folder — veela'; \
             $d.ShowNewFolderButton = $false; \
             if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) { \
                 Write-Output $d.SelectedPath \
             }",
        )
        .and_then(|raw| {
            let t = raw.trim();
            (!t.is_empty()).then(|| PathBuf::from(t))
        });

        #[cfg(not(target_os = "windows"))]
        let selected: Option<PathBuf> = Command::new("zenity")
            .args([
                "--file-selection",
                "--directory",
                "--title=Open Folder — veela",
            ])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| {
                let raw = String::from_utf8_lossy(&o.stdout);
                let trimmed = raw.trim();
                (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
            });

        if let Some(path) = selected {
            let _ = tx.try_send(DialogResult::OpenFolder(path));
        }
    });
}

/// Spawns a non-blocking subtitle picker.
pub fn pick_subtitle(tx: Sender<DialogResult>) {
    thread::spawn(move || {
        #[cfg(target_os = "windows")]
        let selected: Option<PathBuf> = run_windows_ps_dialog(
            "$d = New-Object System.Windows.Forms.OpenFileDialog; \
             $d.Title = 'Add Subtitle File — veela'; \
             $d.Filter = 'Subtitles|*.ass;*.ssa;*.srt;*.vtt|All Files|*.*'; \
             if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) { \
                 Write-Output $d.FileName \
             }",
        )
        .and_then(|raw| {
            let t = raw.trim();
            (!t.is_empty()).then(|| PathBuf::from(t))
        });

        #[cfg(not(target_os = "windows"))]
        let selected: Option<PathBuf> = Command::new("zenity")
            .args([
                "--file-selection",
                "--title=Add Subtitle File — veela",
                "--file-filter=Subtitles | *.ass *.ssa *.srt *.vtt",
                "--file-filter=All files | *",
            ])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| {
                let raw = String::from_utf8_lossy(&o.stdout);
                let trimmed = raw.trim();
                (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
            });

        if let Some(path) = selected {
            let _ = tx.try_send(DialogResult::AddSubtitle(path));
        }
    });
}

/// Spawns a non-blocking archive picker (`.zip` / `.tar`).
pub fn pick_archive(tx: Sender<DialogResult>) {
    thread::spawn(move || {
        #[cfg(target_os = "windows")]
        let selected: Option<PathBuf> = run_windows_ps_dialog(
            "$d = New-Object System.Windows.Forms.OpenFileDialog; \
             $d.Title = 'Open Media Archive — veela'; \
             $d.Filter = 'Archives|*.tar;*.zip'; \
             if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) { \
                 Write-Output $d.FileName \
             }",
        )
        .and_then(|raw| {
            let t = raw.trim();
            (!t.is_empty()).then(|| PathBuf::from(t))
        });

        #[cfg(not(target_os = "windows"))]
        let selected: Option<PathBuf> = Command::new("zenity")
            .args([
                "--file-selection",
                "--title=Open Media Archive — veela",
                "--file-filter=Archives | *.tar *.zip",
            ])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| {
                let raw = String::from_utf8_lossy(&o.stdout);
                let trimmed = raw.trim();
                (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
            });

        if let Some(path) = selected {
            let _ = tx.try_send(DialogResult::OpenArchive(path));
        }
    });
}

/// Spawns a non-blocking save dialog for Convert / Save output.
pub fn pick_convert_output(tx: Sender<DialogResult>) {
    thread::spawn(move || {
        #[cfg(target_os = "windows")]
        let selected: Option<PathBuf> = run_windows_ps_dialog(
            "$d = New-Object System.Windows.Forms.SaveFileDialog; \
             $d.Title = 'Save Converted Media — veela'; \
             $d.FileName = 'output.mkv'; \
             $d.OverwritePrompt = $true; \
             $d.Filter = 'Matroska Video|*.mkv|MP4 Video|*.mp4|WebM Video|*.webm|FLAC Audio|*.flac|Opus Audio|*.opus|All Files|*.*'; \
             if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) { \
                 Write-Output $d.FileName \
             }",
        )
        .and_then(|raw| {
            let t = raw.trim();
            (!t.is_empty()).then(|| PathBuf::from(t))
        });

        #[cfg(not(target_os = "windows"))]
        let selected: Option<PathBuf> = Command::new("zenity")
            .args([
                "--file-selection",
                "--save",
                "--confirm-overwrite",
                "--title=Save Converted Media — veela",
                "--filename=output.mkv",
            ])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| {
                let raw = String::from_utf8_lossy(&o.stdout);
                let trimmed = raw.trim();
                (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
            });

        if let Some(path) = selected {
            let _ = tx.try_send(DialogResult::ConvertOutput(path));
        }
    });
}

/// Parses `"HH:MM:SS"`, `"MM:SS"`, or `"SS"` (with optional fractional seconds) into microseconds.
pub fn parse_time_input(raw: &str) -> Option<i64> {
    let clean = raw.trim();
    if clean.is_empty() {
        return None;
    }
    let parts: Vec<&str> = clean.split(':').collect();
    let total_secs: f64 = match parts.as_slice() {
        [s] => s.parse().ok()?,
        [m, s] => m.parse::<f64>().ok()? * 60.0 + s.parse::<f64>().ok()?,
        [h, m, s] => {
            h.parse::<f64>().ok()? * 3_600.0
                + m.parse::<f64>().ok()? * 60.0
                + s.parse::<f64>().ok()?
        }
        _ => return None,
    };
    if !total_secs.is_finite() || total_secs < 0.0 {
        return None;
    }
    Some((total_secs * 1_000_000.0).round() as i64)
}

#[cfg(test)]
mod tests {
    use super::parse_time_input;

    #[test]
    fn parses_time_inputs() {
        assert_eq!(parse_time_input("90"), Some(90_000_000));
        assert_eq!(parse_time_input("02:30"), Some(150_000_000));
        assert_eq!(parse_time_input("1:02:03.5"), Some(3_723_500_000));
        assert_eq!(parse_time_input("bad"), None);
    }
}
