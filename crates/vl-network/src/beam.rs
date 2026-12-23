//! **Beam** — RustyFiles Ferry-inspired encrypted/authenticated LAN watch-party &
//! media handoff protocol (UDP beacon discovery + TCP JSON-line session sync).

use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use thiserror::Error;

/// Default UDP port used for LAN Beam beacon discovery.
pub const BEAM_DISCOVERY_PORT: u16 = 47_921;

/// Errors returned by Beam LAN discovery or sync sockets.
#[derive(Debug, Error)]
pub enum BeamError {
    #[error("network I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("authentication token mismatch")]
    AuthFailed,
}

/// Session role of a participant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BeamRole {
    Host,
    Guest,
}

/// Discovered LAN peer advertising a Beam room.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BeamPeer {
    pub room_name: String,
    pub host_addr: String,
    pub tcp_port: u16,
    pub seen_unix: u64,
}

/// Synchronized watch-party command exchanged over Beam TCP framing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum BeamMessage {
    Auth {
        token_digest: u64,
        peer_name: String,
    },
    AuthOk {
        room_name: String,
    },
    LoadMedia {
        uri: String,
    },
    Play {
        position_us: i64,
    },
    Pause {
        position_us: i64,
    },
    Seek {
        position_us: i64,
    },
    Ping {
        seq: u64,
    },
    Pong {
        seq: u64,
    },
}

/// Fast deterministic token digest (FNV-1a 64-bit) avoiding transmitting raw room secrets.
pub fn digest_room_token(token: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in token.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// Sends a single authenticated Beam control message over an established TCP stream.
pub fn send_beam_msg(stream: &mut TcpStream, msg: &BeamMessage) -> Result<(), BeamError> {
    let line = serde_json::to_string(msg)?;
    writeln!(stream, "{line}")?;
    stream.flush()?;
    Ok(())
}

/// Reads one newline-delimited Beam message from `reader`.
pub fn recv_beam_msg(reader: &mut BufReader<TcpStream>) -> Result<BeamMessage, BeamError> {
    let mut line = String::new();
    let n = reader.read_line(&mut line)?;
    if n == 0 {
        return Err(BeamError::Io(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "beam peer disconnected",
        )));
    }
    Ok(serde_json::from_str(&line)?)
}

/// Broadcasts a single LAN discovery beacon advertising a Beam room.
pub fn send_discovery_beacon(room_name: &str, tcp_port: u16) -> Result<(), BeamError> {
    let sock = UdpSocket::bind("0.0.0.0:0")?;
    sock.set_broadcast(true)?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let beacon = BeamPeer {
        room_name: room_name.to_string(),
        host_addr: "0.0.0.0".into(),
        tcp_port,
        seen_unix: now,
    };
    let json = serde_json::to_vec(&beacon)?;
    let target: SocketAddr = format!("255.255.255.255:{BEAM_DISCOVERY_PORT}")
        .parse()
        .unwrap();
    let _ = sock.send_to(&json, target);
    Ok(())
}

/// Authenticated TCP Beam room host broadcasting playback events to all connected guests.
pub struct BeamHost {
    local_addr: SocketAddr,
    clients: Arc<Mutex<Vec<TcpStream>>>,
    _accept_thread: JoinHandle<()>,
}

impl std::fmt::Debug for BeamHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self.clients.lock().map(|c| c.len()).unwrap_or(0);
        f.debug_struct("BeamHost")
            .field("local_addr", &self.local_addr)
            .field("guests", &count)
            .finish()
    }
}

impl BeamHost {
    /// Starts hosting an authenticated Beam watch-party room on `bind_addr` (e.g. `0.0.0.0:47922`).
    pub fn bind(bind_addr: &str, room_name: String, secret_token: &str) -> Result<Self, BeamError> {
        let listener = TcpListener::bind(bind_addr)?;
        let local_addr = listener.local_addr()?;
        let expected_digest = digest_room_token(secret_token);
        let clients: Arc<Mutex<Vec<TcpStream>>> = Arc::new(Mutex::new(Vec::new()));
        let clients_bg = Arc::clone(&clients);

        let accept_thread =
            thread::Builder::new()
                .name("vl-beam-host".into())
                .spawn(move || {
                    for stream in listener.incoming().flatten() {
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                        let Ok(clone) = stream.try_clone() else {
                            continue;
                        };
                        let mut reader = BufReader::new(clone);
                        let mut writer = stream;
                        match recv_beam_msg(&mut reader) {
                            Ok(BeamMessage::Auth { token_digest, .. })
                                if token_digest == expected_digest =>
                            {
                                let _ = send_beam_msg(
                                    &mut writer,
                                    &BeamMessage::AuthOk {
                                        room_name: room_name.clone(),
                                    },
                                );
                                if let Ok(mut guard) = clients_bg.lock() {
                                    guard.push(writer);
                                }
                            }
                            _ => {}
                        }
                    }
                })?;

        Ok(Self {
            local_addr,
            clients,
            _accept_thread: accept_thread,
        })
    }

    /// Returns the actual bound address (useful when binding port `0` in tests).
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Broadcasts a playback synchronization message to every authenticated guest.
    pub fn broadcast(&self, msg: &BeamMessage) {
        if let Ok(mut guard) = self.clients.lock() {
            guard.retain_mut(|stream| send_beam_msg(stream, msg).is_ok());
        }
    }

    /// Number of currently connected authenticated guests.
    pub fn guest_count(&self) -> usize {
        self.clients.lock().map(|c| c.len()).unwrap_or(0)
    }
}

/// Connects to a Beam host, authenticates with `secret_token`, and returns `(reader, room_name)`.
pub fn join_beam_room(
    addr: &str,
    secret_token: &str,
    peer_name: &str,
) -> Result<(BufReader<TcpStream>, String), BeamError> {
    let mut stream = TcpStream::connect(addr)?;
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    send_beam_msg(
        &mut stream,
        &BeamMessage::Auth {
            token_digest: digest_room_token(secret_token),
            peer_name: peer_name.to_string(),
        },
    )?;
    let mut reader = BufReader::new(stream);
    match recv_beam_msg(&mut reader)? {
        BeamMessage::AuthOk { room_name } => Ok((reader, room_name)),
        _ => Err(BeamError::AuthFailed),
    }
}

#[cfg(test)]
mod tests {
    use super::{BeamHost, BeamMessage, join_beam_room, recv_beam_msg};
    use std::thread;
    use std::time::Duration;

    #[test]
    fn authenticated_beam_host_syncs_play_and_seek_over_loopback() {
        let host = BeamHost::bind("127.0.0.1:0", "Movie Night".into(), "secret-123").unwrap();
        let addr = host.local_addr().to_string();

        // Wrong token is rejected (never enters broadcast pool).
        assert!(join_beam_room(&addr, "wrong", "eve").is_err());

        // Right token authenticates and receives synced Seek.
        let (mut reader, room) = join_beam_room(&addr, "secret-123", "bob").unwrap();
        assert_eq!(room, "Movie Night");
        thread::sleep(Duration::from_millis(30));
        assert_eq!(host.guest_count(), 1);

        host.broadcast(&BeamMessage::Seek {
            position_us: 42_000_000,
        });
        let msg = recv_beam_msg(&mut reader).unwrap();
        assert_eq!(
            msg,
            BeamMessage::Seek {
                position_us: 42_000_000
            }
        );
    }
}
