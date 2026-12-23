//! Single-instance Unix domain socket IPC matching `vl-launcher`.

use crossbeam_channel::Sender;
#[cfg(unix)]
use std::io::{BufRead, BufReader, Write};
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::thread;
use std::thread::JoinHandle;

/// Returns the per-user Unix socket path used for single-instance handoff.
pub fn socket_path() -> PathBuf {
    if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") {
        return PathBuf::from(runtime).join("veela.sock");
    }
    PathBuf::from("/tmp/veela.sock")
}

/// Attempts to forward a file/URL to an already-running `veela` instance (`< 2 ms`).
#[cfg(unix)]
pub fn try_forward_open(path_or_url: &str) -> bool {
    let Ok(mut stream) = UnixStream::connect(socket_path()) else {
        return false;
    };
    let escaped = path_or_url.replace('\\', "\\\\").replace('"', "\\\"");
    let payload = format!("{{\"cmd\":\"open\",\"path\":\"{escaped}\"}}\n");
    stream.write_all(payload.as_bytes()).is_ok()
}

/// Single-instance forwarding is unavailable without Unix domain sockets.
#[cfg(not(unix))]
pub fn try_forward_open(_path_or_url: &str) -> bool {
    false
}

/// Starts a background listener thread forwarding incoming open paths to `tx`.
pub fn start_ipc_server(tx: Sender<String>) -> Option<JoinHandle<()>> {
    start_ipc_server_at(&socket_path(), tx)
}

/// Starts an IPC listener at an explicit socket path (used in tests).
#[cfg(unix)]
pub fn start_ipc_server_at(sock: &Path, tx: Sender<String>) -> Option<JoinHandle<()>> {
    let _ = std::fs::remove_file(sock);
    let listener = UnixListener::bind(sock).ok()?;
    thread::Builder::new()
        .name("vl-ipc".into())
        .spawn(move || {
            for conn in listener.incoming().flatten() {
                let mut reader = BufReader::new(conn);
                let mut line = String::new();
                if reader.read_line(&mut line).is_ok()
                    && let Some(path) = parse_open_path(&line)
                {
                    let _ = tx.try_send(path);
                }
            }
        })
        .ok()
}

/// Starts an IPC listener at an explicit socket path (used in tests).
#[cfg(not(unix))]
pub fn start_ipc_server_at(_sock: &Path, _tx: Sender<String>) -> Option<JoinHandle<()>> {
    None
}

#[cfg(unix)]
fn parse_open_path(line: &str) -> Option<String> {
    let key = "\"path\":\"";
    let start = line.find(key)? + key.len();
    let rest = &line[start..];
    let mut out = String::new();
    let mut escaped = false;
    for ch in rest.chars() {
        if escaped {
            out.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            return Some(out);
        } else {
            out.push(ch);
        }
    }
    None
}

#[cfg(all(test, unix))]
mod tests {
    use super::{parse_open_path, start_ipc_server_at};
    use crossbeam_channel::bounded;
    use std::io::Write;
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    #[test]
    fn parses_escaped_json_open_command() {
        let line = "{\"cmd\":\"open\",\"path\":\"/home/u/A \\\"B\\\".mkv\"}\n";
        assert_eq!(
            parse_open_path(line).as_deref(),
            Some("/home/u/A \"B\".mkv")
        );
    }

    #[test]
    fn forwards_path_over_unix_socket() {
        let sock = std::env::temp_dir().join(format!("vl-ipc-test-{}.sock", std::process::id()));
        let (tx, rx) = bounded(4);
        let _server = start_ipc_server_at(&sock, tx).expect("bind socket");
        let mut client = UnixStream::connect(&sock).expect("connect socket");
        client
            .write_all(b"{\"cmd\":\"open\",\"path\":\"/tmp/demo.mkv\"}\n")
            .unwrap();
        let got = rx.recv_timeout(Duration::from_millis(500)).unwrap();
        assert_eq!(got, "/tmp/demo.mkv");
        let _ = std::fs::remove_file(&sock);
    }
}
