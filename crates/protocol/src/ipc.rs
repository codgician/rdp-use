use std::{
    fmt,
    io::{self, BufRead, Read, Write},
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use ts_rs::TS;

use crate::{CanonicalTarget, ConnectionPrefs, InputAction};

pub const IPC_VERSION: u32 = 4;
/// Maximum decoded RGBA framebuffer size (sufficient for a 3840×2160 desktop).
pub const MAX_FRAME_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_IPC_REQUEST_BYTES: usize = 1024 * 1024;
/// A base64 frame, echoed request identifiers, and JSON envelope.
pub const MAX_IPC_MESSAGE_BYTES: usize =
    MAX_FRAME_BYTES.div_ceil(3) * 4 + MAX_IPC_REQUEST_BYTES + 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerHandshake {
    pub version: u32,
}

/// The SHA-256 fingerprint that a server's certificate has to have.
/// @compass person-confirms-server-certificate
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fingerprint {
    pub sha256: String,
    /// Whether the operator or a person named it. Otherwise an agent did, and the host
    /// has to trust the certificate as well.
    pub vouched: bool,
}

#[derive(Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DirectRdpAuth {
    pub username: String,
    pub password: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub domain: Option<String>,
}

impl fmt::Debug for DirectRdpAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DirectRdpAuth")
            .field("username", &self.username)
            .field("domain", &self.domain)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AvdConnectAuth {
    pub gateway_hostname: String,
    pub gateway_bearer: String,
    pub load_balance_info: String,
    pub target_hostname: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub aad_target_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub rdpw_content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub username: Option<String>,
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum WorkerRequest {
    Connect {
        version: u32,
        request_id: u64,
        session_id: String,
        generation: u64,
        target: CanonicalTarget,
        prefs: ConnectionPrefs,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tls_fingerprint: Option<Fingerprint>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        direct_auth: Option<DirectRdpAuth>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        avd_auth: Option<AvdConnectAuth>,
    },
    Observe {
        request_id: u64,
        session_id: String,
        generation: u64,
    },
    SendInput {
        request_id: u64,
        session_id: String,
        generation: u64,
        actions: Vec<InputAction>,
    },
    DvcCall {
        request_id: u64,
        session_id: String,
        generation: u64,
        channel: String,
        request: crate::dvc::DvcRequest,
    },
    /// Asks whether the guest holds `channel` open, without contacting the guest.
    DvcStatus {
        request_id: u64,
        session_id: String,
        generation: u64,
        channel: String,
    },
    ClipboardRead {
        request_id: u64,
        session_id: String,
        generation: u64,
    },
    ClipboardWrite {
        request_id: u64,
        session_id: String,
        generation: u64,
        text: String,
    },
    Disconnect {
        request_id: u64,
        session_id: String,
        generation: u64,
    },
    TokenResponse {
        request_id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    Shutdown {
        request_id: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputDelivery {
    Queued,
    HandedOff,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum WorkerErrorCode {
    InvalidMessage,
    IncompatibleVersion,
    AlreadyConnected,
    StaleSession,
    InvalidTarget,
    InvalidFrameGeometry,
    CertificateUntrusted,
    ConnectionFailed,
    NotYetImplemented,
    InputLogFailed,
    ClipboardDisabled,
    ClipboardFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterruptionReason {
    Disconnected,
    Preempted,
    LoggedOff,
    AuthFailed,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum WorkerResponse {
    Hello {
        #[serde(flatten)]
        handshake: WorkerHandshake,
    },
    Connected {
        request_id: u64,
        session_id: String,
        generation: u64,
        width: u32,
        height: u32,
    },
    Frame {
        request_id: u64,
        session_id: String,
        generation: u64,
        width: u32,
        height: u32,
        rgba_base64: String,
    },
    InputAck {
        request_id: u64,
        session_id: String,
        generation: u64,
        queued_vs_handed_off: InputDelivery,
    },
    DvcReply {
        request_id: u64,
        session_id: String,
        generation: u64,
        response: crate::dvc::DvcResponse,
    },
    DvcStatus {
        request_id: u64,
        session_id: String,
        generation: u64,
        open: bool,
    },
    ClipboardText {
        request_id: u64,
        session_id: String,
        generation: u64,
        text: String,
        cached: bool,
    },
    ClipboardAck {
        request_id: u64,
        session_id: String,
        generation: u64,
        announced: bool,
        bytes: usize,
    },
    TokenRequest {
        request_id: u64,
        session_id: String,
        generation: u64,
        scope: String,
        req_cnf: String,
    },
    Interrupted {
        request_id: u64,
        session_id: String,
        generation: u64,
        reason: InterruptionReason,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error_info: Option<u32>,
    },
    Error {
        #[serde(skip_serializing_if = "Option::is_none")]
        request_id: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        generation: Option<u64>,
        code: WorkerErrorCode,
        message: String,
        /// The certificate the server presented, with `CertificateUntrusted`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        certificate_sha256: Option<String>,
    },
}

/// Read one JSON line, bounding its bytes before decoding. EOF mid-message is invalid.
pub fn read_message<T: DeserializeOwned>(
    reader: &mut impl BufRead,
    max_bytes: usize,
) -> io::Result<Option<T>> {
    let mut line = Vec::new();
    let limit = (max_bytes as u64).saturating_add(1);
    if Read::take(reader, limit).read_until(b'\n', &mut line)? == 0 {
        return Ok(None);
    }
    if line.last() == Some(&b'\n') {
        line.pop();
        return serde_json::from_slice(&line)
            .map(Some)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err));
    }
    if line.len() > max_bytes {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "IPC message exceeds size limit",
        ))
    } else {
        Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "incomplete IPC message",
        ))
    }
}

/// Write one JSON line without copying the serialized message into another allocation.
/// A write error is terminal for this IPC stream because it may leave a partial line.
pub fn write_message<T: Serialize>(
    writer: &mut impl Write,
    value: &T,
    max_bytes: usize,
) -> io::Result<()> {
    serde_json::to_writer(
        BoundedWriter {
            inner: &mut *writer,
            remaining: max_bytes,
        },
        value,
    )?;
    writer.write_all(b"\n")?;
    writer.flush()
}

struct BoundedWriter<'a, W> {
    inner: &'a mut W,
    remaining: usize,
}

impl<W: Write> Write for BoundedWriter<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.remaining {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "IPC message exceeds size limit",
            ));
        }
        let written = self.inner.write(bytes)?;
        self.remaining -= written;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}
