//! Optional zero-dependency LAN Web Remote (`--web-remote 0.0.0.0:8080`).
//!
//! Disabled by default; supports optional `--web-token` shared secret authentication.

use crossbeam_channel::Sender;
use serde::Serialize;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use vl_core::{PlaybackCommand, SeekMode};

/// Configuration for the embedded HTTP remote server.
#[derive(Debug, Clone)]
pub struct WebRemoteConfig {
    pub bind_addr: String,
    pub auth_token: Option<String>,
}

/// Live state serialized at `/api/status`.
#[derive(Debug, Clone, Default, Serialize)]
pub struct WebRemoteState {
    pub title: String,
    pub playing: bool,
    pub position_us: i64,
    pub duration_us: i64,
    pub volume: f32,
}

const REMOTE_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>veela Remote</title>
<style>
  :root { color-scheme: dark; }
  body { margin: 0; font-family: system-ui, sans-serif; background: #141518; color: #f2f4f8; display: flex; min-height: 100vh; align-items: center; justify-content: center; }
  .card { width: min(92vw, 400px); background: #1c1e22; border: 1px solid #2e323a; border-radius: 18px; padding: 24px; box-shadow: 0 20px 50px #0008; }
  h1 { margin: 0 0 6px; font-size: 18px; }
  .sub { color: #a6aebc; font-size: 13px; margin-bottom: 18px; font-variant-numeric: tabular-nums; }
  .row { display: flex; gap: 10px; margin-top: 12px; }
  button { flex: 1; padding: 14px; border-radius: 12px; border: 1px solid #2e323a; background: #25282e; color: #f2f4f8; font-size: 15px; cursor: pointer; }
  button.primary { background: #5ba8ff; color: #0b121d; border: none; font-weight: 600; }
</style>
</head>
<body>
<div class="card">
  <h1 id="title">veela</h1>
  <div class="sub" id="time">00:00 / 00:00</div>
  <div class="row">
    <button onclick="cmd('/api/seek/-10')">-10s</button>
    <button class="primary" onclick="cmd('/api/toggle')" id="playBtn">Play / Pause</button>
    <button onclick="cmd('/api/seek/10')">+10s</button>
  </div>
  <div class="row">
    <button onclick="cmd('/api/vol/-10')">Vol -</button>
    <button onclick="cmd('/api/mute')">Mute</button>
    <button onclick="cmd('/api/vol/10')">Vol +</button>
  </div>
</div>
<script>
  const qs = location.search;
  const fmt = us => { const s = Math.max(0, Math.floor(us / 1e6)); return String(Math.floor(s/60)).padStart(2,'0')+':'+String(s%60).padStart(2,'0'); };
  async function cmd(p) { await fetch(p + qs, { method: 'POST' }); refresh(); }
  async function refresh() {
    try {
      const d = await (await fetch('/api/status' + qs)).json();
      document.getElementById('title').textContent = d.title || 'veela';
      document.getElementById('time').textContent = fmt(d.position_us) + ' / ' + fmt(d.duration_us);
      document.getElementById('playBtn').textContent = d.playing ? 'Pause' : 'Play';
    } catch {}
  }
  refresh(); setInterval(refresh, 1000);
</script>
</body>
</html>"#;

/// Starts the optional LAN HTTP remote control server, returning `(bound_addr, join_handle)`.
pub fn start_web_remote(
    config: WebRemoteConfig,
    state: Arc<Mutex<WebRemoteState>>,
    cmd_tx: Sender<PlaybackCommand>,
) -> std::io::Result<(SocketAddr, JoinHandle<()>)> {
    let listener = TcpListener::bind(&config.bind_addr)?;
    let addr = listener.local_addr()?;
    let token = config.auth_token;

    let handle = thread::Builder::new()
        .name("vl-web-remote".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                handle_http(stream, token.as_deref(), &state, &cmd_tx);
            }
        })?;
    Ok((addr, handle))
}

fn handle_http(
    mut stream: TcpStream,
    token: Option<&str>,
    state: &Arc<Mutex<WebRemoteState>>,
    cmd_tx: &Sender<PlaybackCommand>,
) {
    let Ok(clone) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(clone);
    let mut req_line = String::new();
    if reader.read_line(&mut req_line).is_err() {
        return;
    }
    let parts: Vec<&str> = req_line.split_whitespace().collect();
    let Some((_method, full_path)) = parts.first().zip(parts.get(1)) else {
        return;
    };
    let (path, query) = full_path.split_once('?').unwrap_or((full_path, ""));

    if let Some(expected) = token {
        let supplied = query.split('&').find_map(|kv| kv.strip_prefix("token="));
        if supplied != Some(expected) {
            write_resp(
                &mut stream,
                "401 Unauthorized",
                "text/plain",
                "unauthorized",
            );
            return;
        }
    }

    match path {
        "/" => write_resp(
            &mut stream,
            "200 OK",
            "text/html; charset=utf-8",
            REMOTE_HTML,
        ),
        "/api/status" => {
            let body = state
                .lock()
                .ok()
                .and_then(|s| serde_json::to_string(&*s).ok())
                .unwrap_or_else(|| "{}".into());
            write_resp(&mut stream, "200 OK", "application/json", &body);
        }
        "/api/toggle" => {
            let _ = cmd_tx.try_send(PlaybackCommand::TogglePlayPause);
            write_resp(&mut stream, "200 OK", "application/json", "{\"ok\":true}");
        }
        "/api/mute" => {
            let _ = cmd_tx.try_send(PlaybackCommand::ToggleMute);
            write_resp(&mut stream, "200 OK", "application/json", "{\"ok\":true}");
        }
        "/api/seek/-10" => {
            let _ = cmd_tx.try_send(PlaybackCommand::SeekRelative {
                delta_us: -10_000_000,
                mode: SeekMode::Exact,
            });
            write_resp(&mut stream, "200 OK", "application/json", "{\"ok\":true}");
        }
        "/api/seek/10" => {
            let _ = cmd_tx.try_send(PlaybackCommand::SeekRelative {
                delta_us: 10_000_000,
                mode: SeekMode::Exact,
            });
            write_resp(&mut stream, "200 OK", "application/json", "{\"ok\":true}");
        }
        "/api/vol/-10" => {
            let v = state
                .lock()
                .map(|s| (s.volume - 0.1).max(0.0))
                .unwrap_or(0.9);
            let _ = cmd_tx.try_send(PlaybackCommand::SetVolume(v));
            write_resp(&mut stream, "200 OK", "application/json", "{\"ok\":true}");
        }
        "/api/vol/10" => {
            let v = state
                .lock()
                .map(|s| (s.volume + 0.1).min(2.0))
                .unwrap_or(1.1);
            let _ = cmd_tx.try_send(PlaybackCommand::SetVolume(v));
            write_resp(&mut stream, "200 OK", "application/json", "{\"ok\":true}");
        }
        _ => write_resp(&mut stream, "404 Not Found", "text/plain", "not found"),
    }
}

fn write_resp(stream: &mut TcpStream, status: &str, content_type: &str, body: &str) {
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

#[cfg(test)]
mod tests {
    use super::{WebRemoteConfig, WebRemoteState, start_web_remote};
    use crossbeam_channel::bounded;
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::sync::{Arc, Mutex};

    #[test]
    fn web_remote_enforces_token_and_serves_status() {
        let (tx, _rx) = bounded(4);
        let state = Arc::new(Mutex::new(WebRemoteState {
            title: "Test Film".into(),
            playing: true,
            position_us: 12_000_000,
            duration_us: 60_000_000,
            volume: 1.0,
        }));
        let (addr, _h) = start_web_remote(
            WebRemoteConfig {
                bind_addr: "127.0.0.1:0".into(),
                auth_token: Some("tok42".into()),
            },
            state,
            tx,
        )
        .unwrap();

        let mut unauth = TcpStream::connect(addr).unwrap();
        unauth
            .write_all(b"GET /api/status HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .unwrap();
        let mut s1 = String::new();
        unauth.read_to_string(&mut s1).unwrap();
        assert!(s1.contains("401 Unauthorized"));

        let mut ok = TcpStream::connect(addr).unwrap();
        ok.write_all(b"GET /api/status?token=tok42 HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .unwrap();
        let mut s2 = String::new();
        ok.read_to_string(&mut s2).unwrap();
        assert!(s2.contains("200 OK"));
        assert!(s2.contains("Test Film"));
    }
}
