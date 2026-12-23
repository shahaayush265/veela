//! Non-blocking native Linux file/folder/subtitle pickers via `zenity` plus timecode parsing.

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

/// Spawns a non-blocking `zenity` file picker on a background thread.
pub fn pick_open_files(tx: Sender<DialogResult>, add_to_playlist: bool) {
    thread::spawn(move || {
        let out = Command::new("zenity")
            .args([
                "--file-selection",
                "--multiple",
                "--separator=\n",
                "--title=Open Media — veela",
                "--file-filter=Media | *.mkv *.mp4 *.mov *.avi *.webm *.flv *.ts *.m2ts *.mp3 *.flac *.wav *.opus *.ogg *.m4a *.aac",
                "--file-filter=All files | *",
            ])
            .output();
        if let Ok(o) = out
            && o.status.success()
        {
            let paths: Vec<PathBuf> = String::from_utf8_lossy(&o.stdout)
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .collect();
            if !paths.is_empty() {
                let msg = if add_to_playlist {
                    DialogResult::AddPlaylistFiles(paths)
                } else {
                    DialogResult::OpenFiles(paths)
                };
                let _ = tx.try_send(msg);
            }
        }
    });
}

/// Spawns a non-blocking folder picker (indexes into SQLite FTS5 library).
pub fn pick_folder(tx: Sender<DialogResult>) {
    thread::spawn(move || {
        let out = Command::new("zenity")
            .args([
                "--file-selection",
                "--directory",
                "--title=Open Folder — veela",
            ])
            .output();
        if let Ok(o) = out
            && o.status.success()
        {
            let raw = String::from_utf8_lossy(&o.stdout);
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                let _ = tx.try_send(DialogResult::OpenFolder(PathBuf::from(trimmed)));
            }
        }
    });
}

/// Spawns a non-blocking subtitle picker.
pub fn pick_subtitle(tx: Sender<DialogResult>) {
    thread::spawn(move || {
        let out = Command::new("zenity")
            .args([
                "--file-selection",
                "--title=Add Subtitle File — veela",
                "--file-filter=Subtitles | *.ass *.ssa *.srt *.vtt",
                "--file-filter=All files | *",
            ])
            .output();
        if let Ok(o) = out
            && o.status.success()
        {
            let raw = String::from_utf8_lossy(&o.stdout);
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                let _ = tx.try_send(DialogResult::AddSubtitle(PathBuf::from(trimmed)));
            }
        }
    });
}

/// Spawns a non-blocking archive picker (`.zip` / `.tar`).
pub fn pick_archive(tx: Sender<DialogResult>) {
    thread::spawn(move || {
        let out = Command::new("zenity")
            .args([
                "--file-selection",
                "--title=Open Media Archive — veela",
                "--file-filter=Archives | *.tar *.zip",
            ])
            .output();
        if let Ok(o) = out
            && o.status.success()
        {
            let raw = String::from_utf8_lossy(&o.stdout);
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                let _ = tx.try_send(DialogResult::OpenArchive(PathBuf::from(trimmed)));
            }
        }
    });
}

/// Spawns a non-blocking save dialog for Convert / Save output.
pub fn pick_convert_output(tx: Sender<DialogResult>) {
    thread::spawn(move || {
        let out = Command::new("zenity")
            .args([
                "--file-selection",
                "--save",
                "--confirm-overwrite",
                "--title=Save Converted Media — veela",
                "--filename=output.mkv",
            ])
            .output();
        if let Ok(o) = out
            && o.status.success()
        {
            let raw = String::from_utf8_lossy(&o.stdout);
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                let _ = tx.try_send(DialogResult::ConvertOutput(PathBuf::from(trimmed)));
            }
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
