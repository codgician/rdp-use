use std::{
    collections::HashMap,
    io::{ErrorKind, Read, Write},
    net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream},
    time::Duration,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use rdp_use_protocol::dvc::{DvcErrorCode, DvcPayload};
use serde_json::json;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_TUNNEL_READ_BYTES: usize = 256 * 1024;

struct ActiveTunnel {
    stream: TcpStream,
    guest_port: u16,
    channel_epoch: u64,
}

/// Manages guest-side TCP loopback (`127.0.0.1` only) tunnels for `RdpUse.Tunnel.v1`.
#[derive(Default)]
pub struct TunnelManager {
    tunnels: HashMap<u64, ActiveTunnel>,
}

impl TunnelManager {
    pub fn active_count(&self) -> usize {
        self.tunnels.len()
    }

    pub fn close_all_for_old_epoch(&mut self, current_epoch: u64) {
        self.tunnels.retain(|_, t| t.channel_epoch == current_epoch);
    }

    pub fn open(&mut self, stream_id: u64, guest_port: u16, channel_epoch: u64) -> DvcPayload {
        if stream_id == 0 || guest_port == 0 {
            return DvcPayload::Error {
                code: DvcErrorCode::InvalidRequest,
                message: "streamId and guestPort must be non-zero".to_owned(),
            };
        }
        let addr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, guest_port));
        let stream = match TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) {
            Ok(s) => s,
            Err(e) => {
                return DvcPayload::Error {
                    code: DvcErrorCode::IoError,
                    message: format!("failed to connect to 127.0.0.1:{guest_port}: {e}"),
                };
            }
        };
        if let Err(e) = stream.set_nonblocking(true) {
            return DvcPayload::Error {
                code: DvcErrorCode::IoError,
                message: format!("failed to set non-blocking tunnel socket: {e}"),
            };
        }
        self.tunnels.insert(
            stream_id,
            ActiveTunnel {
                stream,
                guest_port,
                channel_epoch,
            },
        );
        DvcPayload::Ok {
            result: json!({
                "streamId": stream_id,
                "guestPort": guest_port,
                "state": "open",
            }),
        }
    }

    /// Exchanges bytes on an open loopback tunnel: writes decoded `data_base64` (if non-empty)
    /// and drains any currently readable bytes up to `MAX_TUNNEL_READ_BYTES`.
    pub fn exchange(&mut self, stream_id: u64, data_base64: &str) -> DvcPayload {
        let Some(tunnel) = self.tunnels.get_mut(&stream_id) else {
            return DvcPayload::Error {
                code: DvcErrorCode::NotFound,
                message: format!("unknown streamId {stream_id}"),
            };
        };

        if !data_base64.is_empty() {
            let bytes = match STANDARD.decode(data_base64) {
                Ok(b) => b,
                Err(e) => {
                    return DvcPayload::Error {
                        code: DvcErrorCode::InvalidRequest,
                        message: format!("invalid tunnel dataBase64: {e}"),
                    };
                }
            };
            if let Err(e) = tunnel.stream.write_all(&bytes) {
                return DvcPayload::Error {
                    code: DvcErrorCode::IoError,
                    message: format!("tunnel write failed: {e}"),
                };
            }
        }

        let mut received = Vec::new();
        let mut buf = [0u8; 16 * 1024];
        let mut eof = false;
        while received.len() < MAX_TUNNEL_READ_BYTES {
            match tunnel.stream.read(&mut buf) {
                Ok(0) => {
                    eof = true;
                    break;
                }
                Ok(n) => {
                    let take = n.min(MAX_TUNNEL_READ_BYTES - received.len());
                    received.extend_from_slice(&buf[..take]);
                }
                Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                Err(err) => {
                    return DvcPayload::Error {
                        code: DvcErrorCode::IoError,
                        message: format!("tunnel read failed: {err}"),
                    };
                }
            }
        }
        if eof {
            self.tunnels.remove(&stream_id);
        }
        DvcPayload::Ok {
            result: json!({
                "streamId": stream_id,
                "dataBase64": STANDARD.encode(&received),
                "bytesRead": received.len(),
                "eof": eof,
            }),
        }
    }

    pub fn close(&mut self, stream_id: u64) -> DvcPayload {
        match self.tunnels.remove(&stream_id) {
            Some(t) => DvcPayload::Ok {
                result: json!({
                    "streamId": stream_id,
                    "guestPort": t.guest_port,
                    "closed": true,
                }),
            },
            None => DvcPayload::Error {
                code: DvcErrorCode::NotFound,
                message: format!("unknown streamId {stream_id}"),
            },
        }
    }
}
