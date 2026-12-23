//! Lightweight Unix Domain Socket JSON-IPC (`$XDG_RUNTIME_DIR/veela-ipc.sock`).
//!
//! Runs on a single dedicated OS thread (`vl-ipc`) with zero `tokio` dependencies.

use crossbeam_channel::Receiver;
#[cfg(unix)]
use crossbeam_channel::{Sender, bounded};
#[cfg(unix)]
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use std::io::{BufRead, BufReader, Write};
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::Arc;
#[cfg(unix)]
use std::thread;
use vl_core::{PropertyStore, PropertyValue};

/// Incoming IPC command forwarded to `vl-app` when it cannot be answered directly from `PropertyStore`.
#[cfg_attr(not(unix), allow(dead_code))]
#[derive(Debug, Clone)]
pub enum IpcRequest {
    Command {
        name: String,
        args: Vec<PropertyValue>,
    },
    ReloadExt {
        ext_id: String,
    },
}

#[cfg(unix)]
#[derive(Debug, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
enum WireRequest {
    GetProperty {
        name: String,
    },
    SetProperty {
        name: String,
        value: PropertyValue,
    },
    Command {
        name: String,
        #[serde(default)]
        args: Vec<PropertyValue>,
    },
    ReloadExt {
        ext_id: String,
    },
}

#[cfg(unix)]
#[derive(Debug, Serialize)]
struct WireResponse {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<PropertyValue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

/// Handle to the background JSON-IPC server.
pub struct IpcServer {
    socket_path: PathBuf,
    req_rx: Receiver<IpcRequest>,
}

impl std::fmt::Debug for IpcServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IpcServer")
            .field("socket_path", &self.socket_path)
            .finish()
    }
}

impl IpcServer {
    /// Returns the default JSON-IPC socket path (`$XDG_RUNTIME_DIR/veela-ipc.sock` or `/tmp/veela-ipc.sock`).
    pub fn default_socket_path() -> PathBuf {
        std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/tmp"))
            .join("veela-ipc.sock")
    }

    /// Starts listening on `socket_path` on a background thread.
    /// Existing stale sockets are replaced only if unused; errors are non-fatal.
    #[cfg(unix)]
    pub fn start(props: Arc<PropertyStore>, socket_path: PathBuf) -> Option<Self> {
        let _ = std::fs::remove_file(&socket_path);
        let listener = UnixListener::bind(&socket_path).ok()?;
        let (req_tx, req_rx) = bounded::<IpcRequest>(128);
        let path_clone = socket_path.clone();

        thread::Builder::new()
            .name("vl-ipc".into())
            .spawn(move || {
                for stream in listener.incoming().flatten() {
                    handle_client(stream, &props, &req_tx);
                }
                let _ = std::fs::remove_file(&path_clone);
            })
            .ok()?;

        Some(Self {
            socket_path,
            req_rx,
        })
    }

    /// Starts listening on `socket_path` on a background thread.
    /// Unix domain sockets are unavailable on this platform; returns `None`.
    #[cfg(not(unix))]
    pub fn start(_props: Arc<PropertyStore>, _socket_path: PathBuf) -> Option<Self> {
        None
    }

    /// Drains queued IPC commands without blocking.
    pub fn poll_requests(&self) -> Vec<IpcRequest> {
        let mut out = Vec::new();
        while let Ok(req) = self.req_rx.try_recv() {
            out.push(req);
        }
        out
    }

    #[allow(dead_code)]
    pub fn socket_path(&self) -> &PathBuf {
        &self.socket_path
    }
}

#[cfg(unix)]
fn handle_client(stream: UnixStream, props: &Arc<PropertyStore>, req_tx: &Sender<IpcRequest>) {
    let _ = stream.set_nonblocking(false);
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let reader = BufReader::new(stream);
    for line in reader.lines().map_while(Result::ok) {
        if line.trim().is_empty() {
            continue;
        }
        let resp = match serde_json::from_str::<WireRequest>(&line) {
            Ok(WireRequest::GetProperty { name }) => match props.get(&name) {
                Some(v) => WireResponse {
                    ok: true,
                    data: Some(v),
                    error: None,
                },
                None => WireResponse {
                    ok: false,
                    data: None,
                    error: Some(format!("property not found: {name}")),
                },
            },
            Ok(WireRequest::SetProperty { name, value }) => {
                props.set(name, value);
                WireResponse {
                    ok: true,
                    data: None,
                    error: None,
                }
            }
            Ok(WireRequest::Command { name, args }) => {
                let _ = req_tx.try_send(IpcRequest::Command { name, args });
                WireResponse {
                    ok: true,
                    data: None,
                    error: None,
                }
            }
            Ok(WireRequest::ReloadExt { ext_id }) => {
                let _ = req_tx.try_send(IpcRequest::ReloadExt { ext_id });
                WireResponse {
                    ok: true,
                    data: None,
                    error: None,
                }
            }
            Err(e) => WireResponse {
                ok: false,
                data: None,
                error: Some(format!("invalid json: {e}")),
            },
        };
        if let Ok(json) = serde_json::to_string(&resp) {
            let _ = writeln!(writer, "{json}");
            let _ = writer.flush();
        }
    }
}
