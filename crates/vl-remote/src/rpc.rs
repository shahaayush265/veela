//! JSON-RPC 2.0 Unix-socket control interface for scripting & automation (`--ipc-rpc`).

use crossbeam_channel::Sender;
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use std::io::{BufRead, BufReader, Write};
#[cfg(unix)]
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::thread;
use std::thread::JoinHandle;
use vl_core::{MediaSource, PlaybackCommand, SeekMode};

/// Incoming JSON-RPC request frame.
#[derive(Debug, Clone, Deserialize)]
pub struct RpcRequest {
    pub jsonrpc: Option<String>,
    pub id: Option<serde_json::Value>,
    pub method: String,
    #[serde(default)]
    pub params: serde_json::Value,
}

/// Outgoing JSON-RPC response frame.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RpcResponse {
    pub jsonrpc: String,
    pub id: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Dispatches a single JSON-RPC request into `PlaybackCommand`s.
pub fn dispatch_rpc(req: &RpcRequest, cmd_tx: &Sender<PlaybackCommand>) -> RpcResponse {
    let ok = |val: serde_json::Value| RpcResponse {
        jsonrpc: "2.0".into(),
        id: req.id.clone(),
        result: Some(val),
        error: None,
    };
    let err = |msg: &str| RpcResponse {
        jsonrpc: "2.0".into(),
        id: req.id.clone(),
        result: None,
        error: Some(msg.to_string()),
    };

    let send_res = match req.method.as_str() {
        "play" => cmd_tx.try_send(PlaybackCommand::Play),
        "pause" => cmd_tx.try_send(PlaybackCommand::Pause),
        "toggle" => cmd_tx.try_send(PlaybackCommand::TogglePlayPause),
        "stop" => cmd_tx.try_send(PlaybackCommand::Stop),
        "mute" => cmd_tx.try_send(PlaybackCommand::ToggleMute),
        "seek" => {
            let Some(us) = req.params.get("position_us").and_then(|v| v.as_i64()) else {
                return err("missing integer param 'position_us'");
            };
            cmd_tx.try_send(PlaybackCommand::SeekTo {
                target_us: us.max(0),
                mode: SeekMode::Exact,
            })
        }
        "set_volume" => {
            let Some(vol) = req.params.get("volume").and_then(|v| v.as_f64()) else {
                return err("missing numeric param 'volume'");
            };
            cmd_tx.try_send(PlaybackCommand::SetVolume((vol as f32).clamp(0.0, 2.0)))
        }
        "set_speed" => {
            let Some(speed) = req.params.get("speed").and_then(|v| v.as_f64()) else {
                return err("missing numeric param 'speed'");
            };
            cmd_tx.try_send(PlaybackCommand::SetSpeed(speed.clamp(0.1, 16.0)))
        }
        "open" => {
            let Some(target) = req.params.get("path").and_then(|v| v.as_str()) else {
                return err("missing string param 'path'");
            };
            let source = if target.contains("://") {
                MediaSource::NetworkUrl(target.to_string())
            } else {
                MediaSource::LocalFile(PathBuf::from(target))
            };
            cmd_tx.try_send(PlaybackCommand::Open {
                source,
                auto_play: true,
                start_us: 0,
            })
        }
        "ping" => return ok(serde_json::json!({ "pong": true })),
        other => return err(&format!("unknown method '{other}'")),
    };

    match send_res {
        Ok(()) => ok(serde_json::json!({ "ok": true })),
        Err(_) => err("playback coordinator unavailable"),
    }
}

/// Spawns a JSON-RPC 2.0 listener on the given Unix socket path.
#[cfg(unix)]
pub fn start_rpc_server(sock: &Path, cmd_tx: Sender<PlaybackCommand>) -> Option<JoinHandle<()>> {
    let _ = std::fs::remove_file(sock);
    let listener = UnixListener::bind(sock).ok()?;
    thread::Builder::new()
        .name("vl-rpc".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let Ok(clone) = stream.try_clone() else {
                    continue;
                };
                let mut reader = BufReader::new(clone);
                let mut writer = stream;
                let mut line = String::new();
                while reader.read_line(&mut line).is_ok_and(|n| n > 0) {
                    let resp = match serde_json::from_str::<RpcRequest>(&line) {
                        Ok(req) => dispatch_rpc(&req, &cmd_tx),
                        Err(e) => RpcResponse {
                            jsonrpc: "2.0".into(),
                            id: None,
                            result: None,
                            error: Some(format!("invalid JSON-RPC: {e}")),
                        },
                    };
                    if let Ok(js) = serde_json::to_string(&resp)
                        && (writeln!(writer, "{js}").is_err() || writer.flush().is_err())
                    {
                        break;
                    }
                    line.clear();
                }
            }
        })
        .ok()
}

/// JSON-RPC Unix socket server is unavailable on this platform; returns `None`.
#[cfg(not(unix))]
pub fn start_rpc_server(_sock: &Path, _cmd_tx: Sender<PlaybackCommand>) -> Option<JoinHandle<()>> {
    None
}

#[cfg(test)]
mod tests {
    use super::{RpcRequest, dispatch_rpc};
    use crossbeam_channel::bounded;
    use vl_core::{PlaybackCommand, SeekMode};

    #[test]
    fn dispatches_valid_rpc_and_rejects_bad_params() {
        let (tx, rx) = bounded(4);
        let req: RpcRequest = serde_json::from_str(
            r#"{"jsonrpc":"2.0","id":1,"method":"seek","params":{"position_us":5000000}}"#,
        )
        .unwrap();
        let resp = dispatch_rpc(&req, &tx);
        assert!(resp.error.is_none());
        assert_eq!(
            rx.recv().unwrap(),
            PlaybackCommand::SeekTo {
                target_us: 5_000_000,
                mode: SeekMode::Exact
            }
        );

        let bad: RpcRequest = serde_json::from_str(r#"{"method":"unknown_cmd"}"#).unwrap();
        assert!(dispatch_rpc(&bad, &tx).error.is_some());
    }
}
