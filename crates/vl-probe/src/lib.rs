//! Out-of-process crash-isolated media prober (`vl-probe-worker`).
//!
//! If a malformed or hostile media file triggers a C parser crash inside FFmpeg,
//! only the helper process dies — the main `veela` window and playlist stay intact.

use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use vl_core::MediaProbeResult;

#[cfg(windows)]
const PROBE_WORKER_BIN: &str = "vl-probe-worker.exe";
#[cfg(not(windows))]
const PROBE_WORKER_BIN: &str = "vl-probe-worker";

/// Request sent from the main process to `vl-probe-worker` as a JSON line.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum ProbeRequest {
    Probe { path: PathBuf },
    Waveform { path: PathBuf, bars: usize },
}

/// Response returned by `vl-probe-worker` as a JSON line.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProbeResponse {
    ProbeOk { result: Box<MediaProbeResult> },
    WaveformOk { peaks: Vec<f32> },
    Err { message: String },
}

/// Supervised handle to a persistent `vl-probe-worker` child process.
#[derive(Debug)]
pub struct ProbeSupervisor {
    bin_path: PathBuf,
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    stdout: Option<BufReader<ChildStdout>>,
}

impl ProbeSupervisor {
    /// Creates a supervisor locating `vl-probe-worker` next to the current executable.
    pub fn discover() -> Option<Self> {
        let exe = std::env::current_exe().ok()?;
        let sibling = exe.parent()?.join(PROBE_WORKER_BIN);
        sibling.is_file().then(|| Self::with_binary(sibling))
    }

    /// Creates a supervisor pinned to an explicit worker binary path.
    pub fn with_binary(bin_path: PathBuf) -> Self {
        Self {
            bin_path,
            child: None,
            stdin: None,
            stdout: None,
        }
    }

    fn ensure_spawned(&mut self) -> Result<(), String> {
        if self.child.is_some() {
            return Ok(());
        }
        let mut cmd = Command::new(&self.bin_path);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn vl-probe-worker: {e}"))?;
        let stdin = child.stdin.take().ok_or("missing worker stdin")?;
        let stdout = child.stdout.take().ok_or("missing worker stdout")?;
        self.stdin = Some(stdin);
        self.stdout = Some(BufReader::new(stdout));
        self.child = Some(child);
        Ok(())
    }

    fn kill_worker(&mut self) {
        self.stdin = None;
        self.stdout = None;
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    /// Sends one request to the worker, automatically recycling it on crash/EOF.
    pub fn request(&mut self, req: &ProbeRequest) -> ProbeResponse {
        if let Err(err) = self.ensure_spawned() {
            return ProbeResponse::Err { message: err };
        }
        let Ok(line) = serde_json::to_string(req) else {
            return ProbeResponse::Err {
                message: "failed to serialize probe request".into(),
            };
        };
        let sent = self
            .stdin
            .as_mut()
            .is_some_and(|w| writeln!(w, "{line}").and_then(|()| w.flush()).is_ok());
        if !sent {
            self.kill_worker();
            return ProbeResponse::Err {
                message: "probe worker crashed or closed stdin".into(),
            };
        }
        let mut resp_line = String::new();
        let read_ok = self
            .stdout
            .as_mut()
            .is_some_and(|r| r.read_line(&mut resp_line).is_ok_and(|n| n > 0));
        if !read_ok {
            self.kill_worker();
            return ProbeResponse::Err {
                message: "probe worker crashed while inspecting media".into(),
            };
        }
        serde_json::from_str(&resp_line).unwrap_or_else(|e| ProbeResponse::Err {
            message: format!("malformed worker response: {e}"),
        })
    }
}

impl Drop for ProbeSupervisor {
    fn drop(&mut self) {
        self.kill_worker();
    }
}
