//! Optional local Whisper auto-subtitle generator (background thread, zero UI blocking).
//!
//! Uses an installed `whisper-cli` / `whisper-cpp` / `whisper` binary and a local GGML model
//! to transcribe the active media file's audio track via `ffmpeg` into a sidecar `.srt` file.

use crossbeam_channel::Sender;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

/// Status messages emitted by the background auto-subtitle worker.
#[derive(Debug, Clone)]
pub enum AutoSubEvent {
    Status(String),
    Ready {
        srt_path: PathBuf,
        target_media: PathBuf,
    },
    Unavailable(String),
    Failed(String),
}

/// Detected local Whisper runtime and model.
#[derive(Debug, Clone)]
pub struct WhisperRuntime {
    pub binary: PathBuf,
    pub model: Option<PathBuf>,
    pub is_python_whisper: bool,
}

fn user_home() -> Option<std::ffi::OsString> {
    std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
}

#[cfg(windows)]
fn configure_no_window(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn configure_no_window(_cmd: &mut Command) {}

fn find_in_path(names: &[&str]) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH").unwrap_or_default();
    let mut dirs: Vec<PathBuf> = std::env::split_paths(&path_var).collect();
    if let Some(home) = user_home() {
        dirs.push(PathBuf::from(home).join(".local/bin"));
    }
    #[cfg(not(windows))]
    {
        dirs.push(PathBuf::from("/usr/local/bin"));
        dirs.push(PathBuf::from("/usr/bin"));
    }
    for name in names {
        for dir in &dirs {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
            #[cfg(windows)]
            if !name.to_ascii_lowercase().ends_with(".exe") {
                let exe_cand = dir.join(format!("{name}.exe"));
                if exe_cand.is_file() {
                    return Some(exe_cand);
                }
            }
        }
    }
    None
}

fn find_ffmpeg() -> Option<PathBuf> {
    #[cfg(windows)]
    let bin_name = "ffmpeg.exe";
    #[cfg(not(windows))]
    let bin_name = "ffmpeg";

    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join(bin_name);
        if sibling.is_file() {
            return Some(sibling);
        }
    }
    find_in_path(&["ffmpeg"])
}

fn find_ggml_model() -> Option<PathBuf> {
    if let Some(env_path) = std::env::var_os("VEELA_WHISPER_MODEL") {
        let p = PathBuf::from(env_path);
        if p.is_file() {
            return Some(p);
        }
    }
    let mut search_dirs: Vec<PathBuf> = Vec::new();
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        search_dirs.push(PathBuf::from(local).join("veela/models"));
    }
    if let Some(home) = user_home() {
        let h = PathBuf::from(home);
        search_dirs.push(h.join(".local/share/veela/models"));
        search_dirs.push(h.join(".cache/whisper"));
        search_dirs.push(h.join(".local/share/whisper.cpp/models"));
    }
    search_dirs.push(PathBuf::from("/usr/share/whisper.cpp/models"));
    search_dirs.push(PathBuf::from("/usr/local/share/whisper.cpp/models"));

    for dir in search_dirs {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut bins: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("bin"))
            })
            .collect();
        bins.sort();
        if let Some(first) = bins.into_iter().next() {
            return Some(first);
        }
    }
    None
}

/// Probes the host for a usable local Whisper binary and optional GGML model.
pub fn detect_whisper() -> Option<WhisperRuntime> {
    if let Some(bin) = find_in_path(&["whisper-cli", "whisper-cpp", "main-whisper"]) {
        return Some(WhisperRuntime {
            binary: bin,
            model: find_ggml_model(),
            is_python_whisper: false,
        });
    }
    if let Some(bin) = find_in_path(&["whisper"]) {
        return Some(WhisperRuntime {
            binary: bin,
            model: None,
            is_python_whisper: true,
        });
    }
    None
}

/// Computes a writable output `.srt` path next to the media file (or in cache dir if read-only).
fn choose_output_srt(media_path: &Path) -> PathBuf {
    let stem = media_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("subtitles");
    if let Some(parent) = media_path.parent() {
        let candidate = parent.join(format!("{stem}.auto.srt"));
        let probe = parent.join(".veela_write_test");
        if std::fs::write(&probe, b"").is_ok() {
            let _ = std::fs::remove_file(&probe);
            return candidate;
        }
    }
    let cache_dir = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(PathBuf::from))
        .or_else(|| user_home().map(|h| PathBuf::from(h).join(".cache")))
        .unwrap_or_else(std::env::temp_dir)
        .join("veela/subs");
    let _ = std::fs::create_dir_all(&cache_dir);
    cache_dir.join(format!("{stem}.auto.srt"))
}

/// Spawns a background thread to generate `.srt` subtitles for `media_path` using local Whisper.
pub fn spawn_generate_subtitles(media_path: PathBuf, tx: Sender<AutoSubEvent>) {
    let _ = thread::Builder::new()
        .name("vl-autosub".into())
        .spawn(move || {
            let Some(rt) = detect_whisper() else {
                let _ = tx.send(AutoSubEvent::Unavailable(
                    "Install `whisper-cli` (whisper.cpp) or `whisper` CLI to generate subtitles offline."
                        .into(),
                ));
                return;
            };
            if !rt.is_python_whisper && rt.model.is_none() {
                let _ = tx.send(AutoSubEvent::Unavailable(
                    "No GGML model found. Place one in ~/.local/share/veela/models/ (or set VEELA_WHISPER_MODEL)."
                        .into(),
                ));
                return;
            }
            let Some(ffmpeg) = find_ffmpeg() else {
                let _ = tx.send(AutoSubEvent::Unavailable(
                    "ffmpeg is required to extract audio for subtitle generation.".into(),
                ));
                return;
            };

            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let tmp_dir = std::env::temp_dir().join(format!("veela_sub_{stamp}"));
            if let Err(err) = std::fs::create_dir_all(&tmp_dir) {
                let _ = tx.send(AutoSubEvent::Failed(format!("Temp dir failed: {err}")));
                return;
            }
            let wav_path = tmp_dir.join("audio.wav");
            let out_base = tmp_dir.join("out");
            let tmp_srt = out_base.with_extension("srt");

            let _ = tx.send(AutoSubEvent::Status("Extracting audio…".into()));
            let mut ff_cmd = Command::new(&ffmpeg);
            configure_no_window(&mut ff_cmd);
            let ff_ok = ff_cmd
                .args(["-y", "-loglevel", "error", "-i"])
                .arg(&media_path)
                .args(["-vn", "-ac", "1", "-ar", "16000", "-f", "wav"])
                .arg(&wav_path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false);

            if !ff_ok || !wav_path.is_file() {
                let _ = std::fs::remove_dir_all(&tmp_dir);
                let _ = tx.send(AutoSubEvent::Failed("Audio extraction failed.".into()));
                return;
            }

            let _ = tx.send(AutoSubEvent::Status("Transcribing locally…".into()));
            let run_ok = if rt.is_python_whisper {
                let mut cmd = Command::new(&rt.binary);
                configure_no_window(&mut cmd);
                cmd.arg(&wav_path)
                    .args(["--output_format", "srt", "--output_dir"])
                    .arg(&tmp_dir)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .map(|s| s.success())
                    .unwrap_or(false)
            } else {
                let model = rt.model.as_deref().unwrap_or_else(|| Path::new(""));
                let mut cmd = Command::new(&rt.binary);
                configure_no_window(&mut cmd);
                cmd.args(["-m"])
                    .arg(model)
                    .args(["-f"])
                    .arg(&wav_path)
                    .args(["-osrt", "-of"])
                    .arg(&out_base)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .map(|s| s.success())
                    .unwrap_or(false)
            };

            let produced = if tmp_srt.is_file() {
                Some(tmp_srt)
            } else {
                let py_srt = tmp_dir.join("audio.srt");
                py_srt.is_file().then_some(py_srt)
            };

            let src_srt = match (run_ok, produced) {
                (true, Some(p)) => p,
                _ => {
                    let _ = std::fs::remove_dir_all(&tmp_dir);
                    let _ = tx.send(AutoSubEvent::Failed(
                        "Whisper failed to generate subtitles.".into(),
                    ));
                    return;
                }
            };

            let final_srt = choose_output_srt(&media_path);
            let copied = std::fs::copy(&src_srt, &final_srt).is_ok();
            let _ = std::fs::remove_dir_all(&tmp_dir);
            if copied && final_srt.is_file() {
                let _ = tx.send(AutoSubEvent::Ready {
                    srt_path: final_srt,
                    target_media: media_path,
                });
            } else {
                let _ = tx.send(AutoSubEvent::Failed("Could not save generated .srt file.".into()));
            }
        });
}

#[cfg(test)]
mod tests {
    use super::choose_output_srt;
    use std::path::Path;

    #[test]
    fn choose_output_srt_uses_auto_srt_extension() {
        let p = choose_output_srt(Path::new("/tmp/sample_video_xyz.mkv"));
        assert_eq!(p.extension().and_then(|e| e.to_str()), Some("srt"));
        assert!(p.to_string_lossy().contains("sample_video_xyz.auto.srt"));
    }
}
