//! VLC-class media tools built over the system `ffmpeg` engine:
//! lossless stream recording, in/out clip export, GIF/WebP conversion, remux/transcode
//! profiles (GPL-ok: `x264`, `x265`, `VP9`, `Opus`, `FLAC`), and HDMI/S/PDIF passthrough config.

use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use thiserror::Error;

/// Errors returned by media conversion, clipping, or recording tools.
#[derive(Debug, Error)]
pub enum MediaToolError {
    #[error("ffmpeg invocation failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("ffmpeg exited with failure status {code:?}: {stderr}")]
    Failed { code: Option<i32>, stderr: String },
    #[error("invalid clip range: start={start_us}us end={end_us}us")]
    InvalidRange { start_us: i64, end_us: i64 },
}

/// Remux/transcode output profiles supported by `vl-media-tools`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TranscodeProfile {
    /// Lossless stream copy (instant, zero quality loss).
    LosslessCopy,
    /// Universal H.264 + AAC MP4 (`libx264`).
    H264Mp4,
    /// High-efficiency H.265 + Opus MKV (`libx265`).
    H265Mkv,
    /// Open WebM VP9 + Opus (`libvpx-vp9`).
    Vp9Webm,
    /// Audio extraction to lossless FLAC.
    AudioFlac,
    /// Audio extraction to compact Opus.
    AudioOpus,
}

impl TranscodeProfile {
    /// Generates the exact `ffmpeg` codec arguments for this profile.
    pub fn ffmpeg_args(self) -> &'static [&'static str] {
        match self {
            Self::LosslessCopy => &["-c", "copy"],
            Self::H264Mp4 => &[
                "-c:v", "libx264", "-preset", "medium", "-crf", "20", "-c:a", "aac", "-b:a", "192k",
            ],
            Self::H265Mkv => &[
                "-c:v", "libx265", "-preset", "medium", "-crf", "23", "-c:a", "libopus", "-b:a",
                "160k",
            ],
            Self::Vp9Webm => &[
                "-c:v",
                "libvpx-vp9",
                "-crf",
                "30",
                "-b:v",
                "0",
                "-c:a",
                "libopus",
                "-b:a",
                "128k",
            ],
            Self::AudioFlac => &["-vn", "-c:a", "flac"],
            Self::AudioOpus => &["-vn", "-c:a", "libopus", "-b:a", "160k"],
        }
    }
}

/// Audio bitstream passthrough mode for HDMI / S/PDIF receivers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PassthroughMode {
    #[default]
    Off,
    Ac3,
    Eac3,
    Dts,
    TrueHd,
    AutoAll,
}

/// Builds FFmpeg CLI arguments for cutting a clip between `start_us` and `end_us`.
pub fn build_clip_args(
    input: &str,
    output: &Path,
    start_us: i64,
    end_us: i64,
    lossless: bool,
) -> Result<Vec<String>, MediaToolError> {
    if start_us < 0 || end_us <= start_us {
        return Err(MediaToolError::InvalidRange { start_us, end_us });
    }
    let start_s = format!("{:.3}", start_us as f64 / 1_000_000.0);
    let dur_s = format!("{:.3}", (end_us - start_us) as f64 / 1_000_000.0);
    let mut args = vec![
        "-y".into(),
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-ss".into(),
        start_s,
        "-i".into(),
        input.to_string(),
        "-t".into(),
        dur_s,
    ];
    if lossless {
        args.extend(
            ["-c", "copy", "-avoid_negative_ts", "make_zero"]
                .into_iter()
                .map(Into::into),
        );
    } else {
        args.extend(
            TranscodeProfile::H264Mp4
                .ffmpeg_args()
                .iter()
                .copied()
                .map(Into::into),
        );
    }
    args.push(output.to_string_lossy().into_owned());
    Ok(args)
}

/// Exports a trimmed clip from `input` to `output`.
pub fn export_clip(
    input: &str,
    output: &Path,
    start_us: i64,
    end_us: i64,
    lossless: bool,
) -> Result<(), MediaToolError> {
    let args = build_clip_args(input, output, start_us, end_us, lossless)?;
    run_ffmpeg(&args)
}

/// Exports an animated GIF preview of `[start_us, end_us]` capped to `max_width` and `fps`.
pub fn export_gif(
    input: &str,
    output: &Path,
    start_us: i64,
    end_us: i64,
    max_width: u32,
    fps: u32,
) -> Result<(), MediaToolError> {
    if start_us < 0 || end_us <= start_us {
        return Err(MediaToolError::InvalidRange { start_us, end_us });
    }
    let start_s = format!("{:.3}", start_us as f64 / 1_000_000.0);
    let dur_s = format!("{:.3}", (end_us - start_us) as f64 / 1_000_000.0);
    let vf = format!(
        "fps={},scale={}:-1:flags=lanczos",
        fps.clamp(1, 30),
        max_width.clamp(120, 1280)
    );
    let args = vec![
        "-y".into(),
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-ss".into(),
        start_s,
        "-i".into(),
        input.to_string(),
        "-t".into(),
        dur_s,
        "-vf".into(),
        vf,
        output.to_string_lossy().into_owned(),
    ];
    run_ffmpeg(&args)
}

/// Remuxes or transcodes `input` using the chosen `TranscodeProfile`.
pub fn transcode(
    input: &str,
    output: &Path,
    profile: TranscodeProfile,
) -> Result<(), MediaToolError> {
    let mut args = vec![
        "-y".into(),
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-i".into(),
        input.to_string(),
    ];
    args.extend(profile.ffmpeg_args().iter().copied().map(Into::into));
    args.push(output.to_string_lossy().into_owned());
    run_ffmpeg(&args)
}

/// Active lossless stream recorder (`ffmpeg -c copy`) finalized cleanly via stdin `"q\n"`.
pub struct StreamRecorder {
    child: Option<Child>,
    output_path: PathBuf,
}

impl std::fmt::Debug for StreamRecorder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamRecorder")
            .field("output_path", &self.output_path)
            .field("active", &self.child.is_some())
            .finish()
    }
}

impl StreamRecorder {
    /// Begins lossless stream recording of `input_url_or_path` to `output_path`.
    pub fn start(input: &str, output_path: PathBuf) -> Result<Self, MediaToolError> {
        if let Some(parent) = output_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let mut cmd = Command::new(resolve_ffmpeg_bin());
        configure_no_window(&mut cmd);
        let child = cmd
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-i",
                input,
                "-c",
                "copy",
            ])
            .arg(&output_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(Self {
            child: Some(child),
            output_path,
        })
    }

    /// Gracefully finalizes the container header/trailer and returns the output path.
    pub fn stop(mut self) -> PathBuf {
        self.finalize();
        self.output_path.clone()
    }

    fn finalize(&mut self) {
        if let Some(mut child) = self.child.take() {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(b"q\n");
                let _ = stdin.flush();
            }
            let _ = child.wait();
        }
    }
}

impl Drop for StreamRecorder {
    fn drop(&mut self) {
        self.finalize();
    }
}

#[cfg(windows)]
const FFMPEG_BIN_NAME: &str = "ffmpeg.exe";
#[cfg(not(windows))]
const FFMPEG_BIN_NAME: &str = "ffmpeg";

fn resolve_ffmpeg_bin() -> PathBuf {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join(FFMPEG_BIN_NAME);
        if sibling.is_file() {
            return sibling;
        }
    }
    PathBuf::from(FFMPEG_BIN_NAME)
}

#[cfg(windows)]
fn configure_no_window(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn configure_no_window(_cmd: &mut Command) {}

fn run_ffmpeg(args: &[String]) -> Result<(), MediaToolError> {
    let mut cmd = Command::new(resolve_ffmpeg_bin());
    configure_no_window(&mut cmd);
    let out = cmd.args(args).output()?;
    if out.status.success() {
        Ok(())
    } else {
        Err(MediaToolError::Failed {
            code: out.status.code(),
            stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{MediaToolError, TranscodeProfile, build_clip_args};
    use std::path::Path;

    #[test]
    fn validates_clip_ranges_and_builds_ffmpeg_args() {
        let err = build_clip_args("in.mkv", Path::new("out.mkv"), 5_000_000, 2_000_000, true);
        assert!(matches!(err, Err(MediaToolError::InvalidRange { .. })));

        let args =
            build_clip_args("in.mkv", Path::new("out.mkv"), 1_500_000, 4_000_000, true).unwrap();
        assert!(args.contains(&"-ss".to_string()));
        assert!(args.contains(&"1.500".to_string()));
        assert!(args.contains(&"2.500".to_string()));
        assert!(args.contains(&"copy".to_string()));
        assert!(TranscodeProfile::H265Mkv.ffmpeg_args().contains(&"libx265"));
    }
}
