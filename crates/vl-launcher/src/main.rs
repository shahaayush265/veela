//! Ultra-lean single-instance socket forwarder (mirrors RustyFiles' `rf-launcher`).
//!
//! Connects to an already-running `veela` Unix socket in `< 2 ms`; if none is running,
//! spawns the main `veela` binary cleanly detached.

use std::process::Command;

#[cfg(unix)]
use std::io::Write;
#[cfg(unix)]
use std::path::PathBuf;

#[cfg(windows)]
const VEELA_BIN: &str = "veela.exe";
#[cfg(not(windows))]
const VEELA_BIN: &str = "veela";

#[cfg(unix)]
fn socket_path() -> PathBuf {
    if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") {
        return PathBuf::from(runtime).join("veela.sock");
    }
    PathBuf::from("/tmp/veela.sock")
}

#[cfg(unix)]
fn try_forward(path: &str) -> bool {
    use std::os::unix::net::UnixStream;

    let Ok(mut stream) = UnixStream::connect(socket_path()) else {
        return false;
    };
    let escaped = path.replace('\\', "\\\\").replace('"', "\\\"");
    let msg = format!("{{\"cmd\":\"open\",\"path\":\"{escaped}\"}}\n");
    stream.write_all(msg.as_bytes()).is_ok()
}

#[cfg(not(unix))]
fn try_forward(_path: &str) -> bool {
    false
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(first) = args.first()
        && try_forward(first)
    {
        return;
    }

    let current = std::env::current_exe().ok();
    let sibling = current
        .as_ref()
        .and_then(|p| p.parent())
        .map(|dir| dir.join(VEELA_BIN))
        .filter(|p| p.is_file());
    let mut cmd = match sibling {
        Some(bin) => Command::new(bin),
        None => Command::new(VEELA_BIN),
    };
    cmd.args(args);
    let _ = cmd.spawn();
}
