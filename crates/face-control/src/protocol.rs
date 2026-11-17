//! Wire format between this app and the Pi executor (mirrors `raspi/protocol.py`).

use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(1);

/// A producer of motor targets; see `arbiter` for how sources are ranked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Manual,
    Playback,
    Algorithm,
}

impl Serialize for Source {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.name())
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename = "frame", rename_all = "camelCase")]
pub struct UdpControlFrame {
    pub frame_id: u64,
    pub timestamp_ns: u128,
    pub timestamp_rfc3339: String,
    pub angles: Vec<f32>,
}

impl UdpControlFrame {
    pub fn new(frame_id: u64, angles: Vec<f32>, now: SystemTime) -> Result<Self> {
        let timestamp_ns = now
            .duration_since(UNIX_EPOCH)
            .context("system clock before UNIX_EPOCH")?
            .as_nanos();
        Ok(Self {
            frame_id,
            timestamp_ns,
            timestamp_rfc3339: rfc3339(now),
            angles,
        })
    }
}

pub fn rfc3339(time: SystemTime) -> String {
    DateTime::<Utc>::from(time).to_rfc3339_opts(chrono::SecondsFormat::Micros, true)
}

#[derive(Deserialize)]
#[serde(tag = "type", rename = "welcome", rename_all = "camelCase")]
struct Welcome {
    accepted: bool,
    config_hash: String,
}

/// Claims the Pi's session from `socket` and checks both sides loaded the same
/// `face.toml`. Frames must then be sent from the same socket.
pub fn handshake(socket: &UdpSocket, endpoint: SocketAddr, local_hash: &str) -> Result<()> {
    socket
        .send_to(br#"{"type":"hello"}"#, endpoint)
        .with_context(|| format!("failed to send hello to {endpoint}"))?;

    let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
    let mut buf = [0u8; 1024];
    let len = loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        ensure!(
            !remaining.is_zero(),
            "no reply from {endpoint} within {HANDSHAKE_TIMEOUT:?}; is servo_server.py running?"
        );
        socket.set_read_timeout(Some(remaining))?;
        match socket.recv_from(&mut buf) {
            Ok((len, from)) if from == endpoint => break len,
            Ok(_) => continue,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                continue
            }
            Err(error) => return Err(error).context(format!("handshake with {endpoint} failed")),
        }
    };

    let welcome: Welcome = serde_json::from_slice(&buf[..len])
        .with_context(|| format!("unexpected handshake reply from {endpoint}"))?;
    ensure!(
        welcome.accepted,
        "{endpoint} is being driven by another host; stop it or wait for its watchdog"
    );
    ensure!(
        welcome.config_hash == local_hash,
        "config/face.toml differs between this PC ({}) and the Pi ({}); sync the file and restart both",
        &local_hash[..12],
        welcome.config_hash.get(..12).unwrap_or(&welcome.config_hash)
    );
    Ok(())
}

/// Ends the Pi session so the servos are released and another host can
/// connect immediately instead of waiting for the Pi watchdog.
pub fn goodbye(socket: &UdpSocket, endpoint: SocketAddr) -> std::io::Result<()> {
    socket.send_to(br#"{"type":"bye"}"#, endpoint).map(drop)
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;

    /// Binds a fake Pi that answers one hello with `reply` (if any).
    fn fake_pi(reply: Option<&'static str>) -> SocketAddr {
        let pi = UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = pi.local_addr().unwrap();
        thread::spawn(move || {
            let mut buf = [0u8; 64];
            let (len, from) = pi.recv_from(&mut buf).unwrap();
            assert_eq!(&buf[..len], br#"{"type":"hello"}"#);
            if let Some(reply) = reply {
                pi.send_to(reply.as_bytes(), from).unwrap();
            }
        });
        addr
    }

    fn host() -> UdpSocket {
        UdpSocket::bind("127.0.0.1:0").unwrap()
    }

    const HASH: &str = "0123456789abcdef0123456789abcdef";

    #[test]
    fn handshake_accepts_matching_config() {
        let pi = fake_pi(Some(
            r#"{"type":"welcome","accepted":true,"configHash":"0123456789abcdef0123456789abcdef"}"#,
        ));
        handshake(&host(), pi, HASH).unwrap();
    }

    #[test]
    fn handshake_rejects_config_mismatch() {
        let pi = fake_pi(Some(
            r#"{"type":"welcome","accepted":true,"configHash":"ffffffffffffffffffff"}"#,
        ));
        let error = handshake(&host(), pi, HASH).unwrap_err().to_string();
        assert!(error.contains("differs"), "{error}");
    }

    #[test]
    fn handshake_rejects_busy_pi() {
        let pi = fake_pi(Some(
            r#"{"type":"welcome","accepted":false,"configHash":"0123456789abcdef0123456789abcdef"}"#,
        ));
        let error = handshake(&host(), pi, HASH).unwrap_err().to_string();
        assert!(error.contains("another host"), "{error}");
    }

    #[test]
    fn handshake_times_out_without_reply() {
        let error = handshake(&host(), fake_pi(None), HASH)
            .unwrap_err()
            .to_string();
        assert!(error.contains("no reply"), "{error}");
    }

    #[test]
    fn frames_are_tagged_for_the_pi() {
        let frame = UdpControlFrame::new(1, vec![90.0; 32], SystemTime::now());
        let json = serde_json::to_value(frame.unwrap()).unwrap();
        assert_eq!(json["type"], "frame");
        assert_eq!(json["frameId"], 1);
    }
}
