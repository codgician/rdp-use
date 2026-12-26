//! Shared Dynamic Virtual Channel (DVC) protocol between host (`rdp-worker`/`rdp-use`)
//! and the guest Windows companion (`rdp-use-companion`).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::Rect;

pub const DVC_PROTOCOL_VERSION: u32 = 1;

/// Independent DVC channels per `session-transport-isolation`.
pub const DVC_CHANNEL_CONTROL: &str = "RdpUse.Control.v1";
pub const DVC_CHANNEL_MAINTENANCE: &str = "RdpUse.Maintenance.v1";
pub const DVC_CHANNEL_TUNNEL: &str = "RdpUse.Tunnel.v1";

/// Maximum serialized DVC message size (4 MiB).
pub const MAX_DVC_FRAME_BYTES: usize = 4 * 1024 * 1024;
/// Maximum single file slice size for `file_read` / `file_write` chunks (512 KiB).
pub const MAX_FILE_SLICE_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DvcErrorCode {
    InvalidRequest,
    Unsupported,
    Busy,
    NotFound,
    Conflict,
    RequestIdConflict,
    StaleEpoch,
    AuthorityDenied,
    DigestMismatch,
    OffsetGap,
    OverwriteRequired,
    DesktopUnavailable,
    ElevationUnavailable,
    ChannelDisabled,
    IoError,
    Internal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ElevationMode {
    Limited,
    Elevated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalHolder {
    Human,
    Agent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileEncoding {
    Utf8,
    Base64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DvcRequest {
    pub version: u32,
    pub channel_epoch: u64,
    pub request_id: String,
    pub caller: String,
    pub op: DvcOp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DvcOp {
    // --- Maintenance channel ---
    Ping,
    GuestInfo,
    UpdateStatus,
    UpdateActivate {
        #[serde(rename = "expectedSha256")]
        expected_sha256: String,
        #[serde(rename = "expectedBytes")]
        expected_bytes: u64,
    },

    // --- Windows & UIA (read-only snapshot) ---
    WindowList {
        #[serde(rename = "titleContains", skip_serializing_if = "Option::is_none")]
        title_contains: Option<String>,
        #[serde(rename = "processName", skip_serializing_if = "Option::is_none")]
        process_name: Option<String>,
        #[serde(rename = "waitMs", default)]
        wait_ms: u32,
    },
    WindowActivate {
        #[serde(rename = "windowRef")]
        window_ref: String,
    },
    WindowState {
        #[serde(rename = "windowRef", skip_serializing_if = "Option::is_none")]
        window_ref: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        query: Option<String>,
        #[serde(rename = "interactiveOnly", default)]
        interactive_only: bool,
        #[serde(default)]
        compact: bool,
    },

    // --- Explicit-executable commands (no implicit shell) ---
    CommandRun {
        executable: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
        elevation: ElevationMode,
        #[serde(rename = "waitMs", default)]
        wait_ms: u32,
        #[serde(rename = "timeoutMs", default)]
        timeout_ms: u32,
    },
    CommandRead {
        #[serde(rename = "runId")]
        run_id: String,
        cursor: u64,
    },
    CommandStdin {
        #[serde(rename = "runId")]
        run_id: String,
        data: String,
        #[serde(default)]
        eof: bool,
    },
    CommandCancel {
        #[serde(rename = "runId")]
        run_id: String,
    },

    // --- Interactive ConPTY terminals ---
    TerminalCreate {
        cols: u16,
        rows: u16,
        #[serde(skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
    },
    TerminalList,
    TerminalRead {
        #[serde(rename = "terminalId")]
        terminal_id: String,
        cursor: u64,
    },
    TerminalControl {
        #[serde(rename = "terminalId")]
        terminal_id: String,
        holder: TerminalHolder,
    },
    TerminalInput {
        #[serde(rename = "terminalId")]
        terminal_id: String,
        epoch: u64,
        data: String,
    },
    TerminalResize {
        #[serde(rename = "terminalId")]
        terminal_id: String,
        epoch: u64,
        cols: u16,
        rows: u16,
    },
    TerminalClose {
        #[serde(rename = "terminalId")]
        terminal_id: String,
        epoch: u64,
    },

    // --- Guest file transfer ---
    FileRead {
        path: String,
        #[serde(default)]
        offset: u64,
        #[serde(rename = "maxBytes")]
        max_bytes: u32,
        encoding: FileEncoding,
    },
    FileList {
        path: String,
        limit: u32,
    },
    FileWrite {
        path: String,
        offset: u64,
        #[serde(rename = "dataBase64")]
        data_base64: String,
        #[serde(rename = "totalSize")]
        total_size: u64,
        #[serde(rename = "expectedSha256")]
        expected_sha256: String,
        #[serde(default)]
        overwrite: bool,
    },

    // --- Loopback-only tunnel (guest 127.0.0.1 only) ---
    TunnelOpen {
        #[serde(rename = "streamId")]
        stream_id: u64,
        #[serde(rename = "guestPort")]
        guest_port: u16,
    },
    TunnelData {
        #[serde(rename = "streamId")]
        stream_id: u64,
        #[serde(rename = "dataBase64")]
        data_base64: String,
    },
    TunnelClose {
        #[serde(rename = "streamId")]
        stream_id: u64,
    },
}

impl DvcOp {
    /// The channel that carries this operation. Callers name an operation, never a
    /// channel, so this is the only place that routes one.
    pub fn channel(&self) -> &'static str {
        match self {
            Self::Ping | Self::GuestInfo | Self::UpdateStatus | Self::UpdateActivate { .. } => {
                DVC_CHANNEL_MAINTENANCE
            }
            Self::TunnelOpen { .. } | Self::TunnelData { .. } | Self::TunnelClose { .. } => {
                DVC_CHANNEL_TUNNEL
            }
            Self::WindowList { .. }
            | Self::WindowActivate { .. }
            | Self::WindowState { .. }
            | Self::CommandRun { .. }
            | Self::CommandRead { .. }
            | Self::CommandStdin { .. }
            | Self::CommandCancel { .. }
            | Self::TerminalCreate { .. }
            | Self::TerminalList
            | Self::TerminalRead { .. }
            | Self::TerminalControl { .. }
            | Self::TerminalInput { .. }
            | Self::TerminalResize { .. }
            | Self::TerminalClose { .. }
            | Self::FileRead { .. }
            | Self::FileList { .. }
            | Self::FileWrite { .. } => DVC_CHANNEL_CONTROL,
        }
    }

    /// The operation's wire `type`.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Ping => "ping",
            Self::GuestInfo => "guest_info",
            Self::UpdateStatus => "update_status",
            Self::UpdateActivate { .. } => "update_activate",
            Self::WindowList { .. } => "window_list",
            Self::WindowActivate { .. } => "window_activate",
            Self::WindowState { .. } => "window_state",
            Self::CommandRun { .. } => "command_run",
            Self::CommandRead { .. } => "command_read",
            Self::CommandStdin { .. } => "command_stdin",
            Self::CommandCancel { .. } => "command_cancel",
            Self::TerminalCreate { .. } => "terminal_create",
            Self::TerminalList => "terminal_list",
            Self::TerminalRead { .. } => "terminal_read",
            Self::TerminalControl { .. } => "terminal_control",
            Self::TerminalInput { .. } => "terminal_input",
            Self::TerminalResize { .. } => "terminal_resize",
            Self::TerminalClose { .. } => "terminal_close",
            Self::FileRead { .. } => "file_read",
            Self::FileList { .. } => "file_list",
            Self::FileWrite { .. } => "file_write",
            Self::TunnelOpen { .. } => "tunnel_open",
            Self::TunnelData { .. } => "tunnel_data",
            Self::TunnelClose { .. } => "tunnel_close",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DvcResponse {
    pub version: u32,
    pub channel_epoch: u64,
    pub request_id: String,
    #[serde(flatten)]
    pub payload: DvcPayload,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum DvcPayload {
    Ok { result: serde_json::Value },
    Error { code: DvcErrorCode, message: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowDescriptor {
    pub window_ref: String,
    pub title: String,
    pub process_name: String,
    pub bounds: Rect,
    pub foreground: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
}

/// Validates a lowercase or uppercase 64-hex SHA-256 digest string.
pub fn valid_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Validates a DVC request's static framing and security invariants before dispatch.
pub fn validate_request(req: &DvcRequest) -> Result<(), (DvcErrorCode, &'static str)> {
    if req.version != DVC_PROTOCOL_VERSION {
        return Err((
            DvcErrorCode::Unsupported,
            "unsupported DVC protocol version",
        ));
    }
    if req.request_id.trim().is_empty() || req.caller.trim().is_empty() {
        return Err((
            DvcErrorCode::InvalidRequest,
            "requestId and caller must be non-empty",
        ));
    }
    match &req.op {
        DvcOp::UpdateActivate {
            expected_sha256,
            expected_bytes,
        } if !valid_sha256_hex(expected_sha256) || *expected_bytes == 0 => {
            return Err((
                DvcErrorCode::InvalidRequest,
                "update_activate requires a valid 64-hex SHA-256 and non-zero expectedBytes",
            ));
        }
        DvcOp::CommandRun { executable, .. } if executable.trim().is_empty() => {
            return Err((
                DvcErrorCode::InvalidRequest,
                "command_run requires an explicit non-empty executable",
            ));
        }
        DvcOp::FileRead { max_bytes, .. }
            if *max_bytes == 0 || *max_bytes as usize > MAX_FILE_SLICE_BYTES =>
        {
            return Err((
                DvcErrorCode::InvalidRequest,
                "file_read maxBytes must be within 1..=524288",
            ));
        }
        DvcOp::FileWrite {
            expected_sha256, ..
        } if !valid_sha256_hex(expected_sha256) => {
            return Err((
                DvcErrorCode::InvalidRequest,
                "file_write requires a valid 64-hex expectedSha256",
            ));
        }
        DvcOp::TunnelOpen { guest_port, .. } if *guest_port == 0 => {
            return Err((
                DvcErrorCode::InvalidRequest,
                "tunnel_open requires a non-zero loopback guestPort",
            ));
        }
        _ => {}
    }
    Ok(())
}

/// Encodes a DVC message as a 4-byte little-endian length prefix followed by UTF-8 JSON.
pub fn encode_frame<T: Serialize>(msg: &T) -> Result<Vec<u8>, String> {
    let json = serde_json::to_vec(msg).map_err(|e| format!("serialize DVC message: {e}"))?;
    if json.len() > MAX_DVC_FRAME_BYTES {
        return Err(format!(
            "DVC frame exceeds {MAX_DVC_FRAME_BYTES} byte cap ({} bytes)",
            json.len()
        ));
    }
    let len = u32::try_from(json.len()).map_err(|_| "DVC frame length overflow".to_owned())?;
    let mut out = Vec::with_capacity(4 + json.len());
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&json);
    Ok(out)
}

/// Attempts to decode one complete 4-byte LE length-prefixed JSON frame from `buf`,
/// draining the consumed bytes on success. Returns `Ok(None)` when more bytes are needed.
pub fn try_decode_frame<T: for<'de> Deserialize<'de>>(
    buf: &mut Vec<u8>,
) -> Result<Option<T>, String> {
    if buf.len() < 4 {
        return Ok(None);
    }
    let len = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    if len == 0 || len > MAX_DVC_FRAME_BYTES {
        return Err(format!(
            "invalid DVC frame length {len} (allowed 1..={MAX_DVC_FRAME_BYTES})"
        ));
    }
    if buf.len() < 4 + len {
        return Ok(None);
    }
    let msg = serde_json::from_slice::<T>(&buf[4..4 + len])
        .map_err(|e| format!("decode DVC JSON frame: {e}"))?;
    buf.drain(..4 + len);
    Ok(Some(msg))
}
