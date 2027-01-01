use std::{
    borrow::Cow,
    fs::{File, OpenOptions},
    io::{self, BufWriter, Write},
    path::{Path, PathBuf},
};

use rdp_use_companion::CompanionCore;
use rdp_use_protocol::{
    CanonicalTarget, ConnectionPrefs, InputAction,
    dvc::{DvcRequest, DvcResponse},
    frame::rgba_len,
    ipc::{
        AvdConnectAuth, DirectRdpAuth, Fingerprint, InputDelivery, InterruptionReason,
        MAX_FRAME_BYTES, WorkerErrorCode,
    },
};

#[derive(Debug, Clone)]
pub(crate) struct DisconnectInfo {
    pub reason: InterruptionReason,
    pub detail: String,
    pub error_info: Option<u32>,
}

pub(crate) struct BackendError {
    pub code: WorkerErrorCode,
    pub message: Cow<'static, str>,
    pub disconnect: Option<DisconnectInfo>,
    /// The fingerprint of the certificate that was not trusted.
    pub certificate_sha256: Option<String>,
}

impl BackendError {
    pub const STALE_SESSION: Self = Self::new(
        WorkerErrorCode::StaleSession,
        "worker is not connected to this session generation",
    );
    pub const CLIPBOARD_DISABLED: Self = Self::new(
        WorkerErrorCode::ClipboardDisabled,
        "RDP clipboard channel is disabled for this session",
    );
    pub const CLIPBOARD_NUL: Self = Self::new(
        WorkerErrorCode::InvalidMessage,
        "clipboard text must not contain NUL bytes",
    );

    pub const fn new(code: WorkerErrorCode, message: &'static str) -> Self {
        Self {
            code,
            message: Cow::Borrowed(message),
            disconnect: None,
            certificate_sha256: None,
        }
    }

    pub fn untrusted_certificate(sha256: String) -> Self {
        Self {
            certificate_sha256: Some(sha256),
            ..Self::new(
                WorkerErrorCode::CertificateUntrusted,
                "the server's certificate is not trusted",
            )
        }
    }

    pub fn disconnected(info: DisconnectInfo) -> Self {
        Self {
            code: WorkerErrorCode::StaleSession,
            message: Cow::Owned(info.detail.clone()),
            disconnect: Some(info),
            certificate_sha256: None,
        }
    }
}

pub(crate) struct RgbaFrame {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

// The mock and no-libfreerdp build do not inspect connection authority.
#[cfg_attr(not(has_freerdp3), allow(dead_code))]
pub(crate) struct ConnectParams<'a> {
    pub target: &'a CanonicalTarget,
    pub prefs: &'a ConnectionPrefs,
    pub tls_fingerprint: Option<&'a Fingerprint>,
    pub direct_auth: Option<&'a DirectRdpAuth>,
    pub avd_auth: Option<&'a AvdConnectAuth>,
}

pub(crate) type TokenRequester<'a> = dyn FnMut(&str, &str) -> Result<String, String> + 'a;

pub(crate) trait TransportBackend {
    fn connect(
        &mut self,
        params: ConnectParams<'_>,
        request_token: &mut TokenRequester<'_>,
    ) -> Result<(u32, u32), BackendError>;
    fn capture_rgba(&mut self) -> Result<&RgbaFrame, BackendError>;
    fn send_input(&mut self, actions: &[InputAction]) -> Result<InputDelivery, BackendError>;
    fn dvc_call(&mut self, channel: &str, request: DvcRequest)
    -> Result<DvcResponse, BackendError>;
    /// Whether the guest holds `channel` open, known without contacting it.
    fn dvc_open(&self, channel: &str) -> Result<bool, BackendError>;
    /// Returns the guest clipboard text and whether it was served from cache.
    fn clipboard_read(&mut self) -> Result<(String, bool), BackendError>;
    /// Announces `text` to the guest clipboard without pasting it; returns
    /// whether the format list was announced and the stored byte count.
    fn clipboard_write(&mut self, text: &str) -> Result<(bool, usize), BackendError>;
    fn disconnect(&mut self);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MockDropMode {
    None,
    CrashOnInput,
    DisconnectOnObserve(InterruptionReason),
}

pub(crate) struct MockBackend {
    frame: Option<RgbaFrame>,
    input_count: u64,
    observe_count: u64,
    input_log: Option<BufWriter<File>>,
    drop_mode: MockDropMode,
    companion: CompanionCore,
    /// The companion runs only while this file exists; without a path it always runs.
    companion_file: Option<PathBuf>,
    /// Holds the fingerprint of the self-signed certificate to present. Without a
    /// path the mock server is always trusted.
    certificate_file: Option<PathBuf>,
    clipboard_enabled: bool,
    clipboard_text: String,
}
impl MockBackend {
    pub fn new(
        input_log: Option<&Path>,
        drop_mode: MockDropMode,
        companion_file: Option<PathBuf>,
        certificate_file: Option<PathBuf>,
    ) -> io::Result<Self> {
        let input_log = input_log
            .map(|path| {
                OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                    .map(BufWriter::new)
            })
            .transpose()?;
        Ok(Self {
            frame: None,
            input_count: 0,
            observe_count: 0,
            input_log,
            drop_mode,
            companion: CompanionCore::new(1, None),
            companion_file,
            certificate_file,
            clipboard_enabled: false,
            clipboard_text: String::new(),
        })
    }
}

impl TransportBackend for MockBackend {
    fn connect(
        &mut self,
        params: ConnectParams<'_>,
        _request_token: &mut TokenRequester<'_>,
    ) -> Result<(u32, u32), BackendError> {
        if let Some(path) = &self.certificate_file {
            let certificate = std::fs::read_to_string(path).map_err(|_| {
                BackendError::new(
                    WorkerErrorCode::ConnectionFailed,
                    "mock server could not read its certificate file",
                )
            })?;
            let certificate = certificate.trim();
            if params
                .tls_fingerprint
                .is_none_or(|expected| !expected.vouched || expected.sha256 != certificate)
            {
                return Err(BackendError::untrusted_certificate(certificate.to_owned()));
            }
        }
        let ConnectionPrefs {
            width,
            height,
            clipboard,
            ..
        } = *params.prefs;
        let invalid_geometry = || {
            BackendError::new(
                WorkerErrorCode::InvalidFrameGeometry,
                "requested framebuffer dimensions exceed the worker limit or are zero",
            )
        };
        let length = rgba_len(width, height).map_err(|_| invalid_geometry())?;
        if length > MAX_FRAME_BYTES {
            return Err(invalid_geometry());
        }

        let mut pixels = Vec::with_capacity(length);
        for y in 0..height {
            let row_band = (y / 32 % 2) as u8;
            for x in 0..width {
                let col_band = (x / 32 % 2) as u8;
                pixels.extend_from_slice(&[24 + 20 * col_band, 42 + 20 * row_band, 66, 255]);
            }
        }
        self.frame = Some(RgbaFrame {
            width,
            height,
            pixels,
        });
        self.input_count = 0;
        self.observe_count = 0;
        self.clipboard_enabled = clipboard;
        self.clipboard_text.clear();
        Ok((width, height))
    }

    fn capture_rgba(&mut self) -> Result<&RgbaFrame, BackendError> {
        if let MockDropMode::DisconnectOnObserve(reason) = self.drop_mode {
            self.observe_count = self.observe_count.saturating_add(1);
            if self.observe_count >= 2 {
                self.frame = None;
                let (detail, error_info) = match reason {
                    InterruptionReason::Preempted => (
                        "ERRINFO_DISCONNECTED_BY_OTHER_CONNECTION (0x00000005): another connection replaced this session".to_owned(),
                        Some(0x0000_0005),
                    ),
                    InterruptionReason::LoggedOff => (
                        "ERRINFO_LOGOFF_BY_USER (0x0000000c): user logged off".to_owned(),
                        Some(0x0000_000c),
                    ),
                    InterruptionReason::AuthFailed => (
                        "ERRINFO_SERVER_FRESH_CREDENTIALS_REQUIRED (0x0000000a): fresh credentials required".to_owned(),
                        Some(0x0000_000a),
                    ),
                    InterruptionReason::Disconnected => (
                        "simulated transient transport disconnect".to_owned(),
                        None,
                    ),
                };
                return Err(BackendError::disconnected(DisconnectInfo {
                    reason,
                    detail,
                    error_info,
                }));
            }
        }
        self.frame.as_ref().ok_or(BackendError::STALE_SESSION)
    }

    fn send_input(&mut self, actions: &[InputAction]) -> Result<InputDelivery, BackendError> {
        let frame = self.frame.as_mut().ok_or(BackendError::STALE_SESSION)?;
        if let Some(log) = &mut self.input_log {
            log_received_input(log, actions).map_err(|_| {
                BackendError::new(
                    WorkerErrorCode::InputLogFailed,
                    "mock receiver could not write its input log",
                )
            })?;
        }
        // A small marker changes on receipt, without embedding input text or
        // changing the geometry of the connected desktop.
        if !actions.is_empty() {
            self.input_count = self.input_count.wrapping_add(actions.len() as u64);
            let [r, g, b, ..] = self.input_count.to_le_bytes();
            let stride = frame.width as usize * 4;
            let marker_bytes = frame.width.min(8) as usize * 4;
            for row in frame.pixels.chunks_exact_mut(stride).take(8) {
                for pixel in row[..marker_bytes].as_chunks_mut::<4>().0 {
                    *pixel = [r, g, b, 255];
                }
            }
        }
        if self.drop_mode == MockDropMode::CrashOnInput {
            std::process::abort();
        }
        Ok(InputDelivery::HandedOff)
    }

    fn dvc_call(
        &mut self,
        channel: &str,
        request: DvcRequest,
    ) -> Result<DvcResponse, BackendError> {
        if !self.dvc_open(channel)? {
            return Ok(channel_disabled(
                request,
                format!("companion DVC channel '{channel}' is not connected on this guest session"),
            ));
        }
        Ok(self.companion.handle(request))
    }

    fn dvc_open(&self, _channel: &str) -> Result<bool, BackendError> {
        if self.frame.is_none() {
            return Err(BackendError::STALE_SESSION);
        }
        Ok(self
            .companion_file
            .as_ref()
            .is_none_or(|path| path.exists()))
    }

    fn clipboard_read(&mut self) -> Result<(String, bool), BackendError> {
        if self.frame.is_none() {
            return Err(BackendError::STALE_SESSION);
        }
        if !self.clipboard_enabled {
            return Err(BackendError::CLIPBOARD_DISABLED);
        }
        Ok((self.clipboard_text.clone(), true))
    }

    fn clipboard_write(&mut self, text: &str) -> Result<(bool, usize), BackendError> {
        if self.frame.is_none() {
            return Err(BackendError::STALE_SESSION);
        }
        if !self.clipboard_enabled {
            return Err(BackendError::CLIPBOARD_DISABLED);
        }
        if text.as_bytes().contains(&0) {
            return Err(BackendError::CLIPBOARD_NUL);
        }
        self.clipboard_text.clear();
        self.clipboard_text.push_str(text);
        Ok((true, text.len()))
    }

    fn disconnect(&mut self) {
        self.frame = None;
        self.clipboard_enabled = false;
        self.clipboard_text.clear();
    }
}

/// The answer to `request` when no companion can receive it.
pub(crate) fn channel_disabled(request: DvcRequest, message: String) -> DvcResponse {
    DvcResponse {
        version: rdp_use_protocol::dvc::DVC_PROTOCOL_VERSION,
        channel_epoch: request.channel_epoch,
        request_id: request.request_id,
        payload: rdp_use_protocol::dvc::DvcPayload::Error {
            code: rdp_use_protocol::dvc::DvcErrorCode::ChannelDisabled,
            message,
        },
    }
}

fn log_received_input(log: &mut BufWriter<File>, actions: &[InputAction]) -> io::Result<()> {
    for action in actions {
        serde_json::to_writer(&mut *log, action)?;
        log.write_all(b"\n")?;
    }
    // The receiver-side log must be visible even when the process is killed
    // after handling input and before sending the acknowledgement.
    log.flush()
}

#[cfg(not(has_freerdp3))]
#[derive(Default)]
pub(crate) struct FreeRdpBackend {
    _unavailable: (),
}

#[cfg(not(has_freerdp3))]
impl TransportBackend for FreeRdpBackend {
    fn connect(
        &mut self,
        _params: ConnectParams<'_>,
        _request_token: &mut TokenRequester<'_>,
    ) -> Result<(u32, u32), BackendError> {
        Err(FREERDP_UNAVAILABLE)
    }

    fn capture_rgba(&mut self) -> Result<&RgbaFrame, BackendError> {
        Err(FREERDP_UNAVAILABLE)
    }

    fn send_input(&mut self, _actions: &[InputAction]) -> Result<InputDelivery, BackendError> {
        Err(FREERDP_UNAVAILABLE)
    }

    fn dvc_call(
        &mut self,
        _channel: &str,
        request: DvcRequest,
    ) -> Result<DvcResponse, BackendError> {
        Ok(channel_disabled(
            request,
            "worker built without libfreerdp3".to_owned(),
        ))
    }

    fn dvc_open(&self, _channel: &str) -> Result<bool, BackendError> {
        Ok(false)
    }

    fn clipboard_read(&mut self) -> Result<(String, bool), BackendError> {
        Err(FREERDP_UNAVAILABLE)
    }

    fn clipboard_write(&mut self, _text: &str) -> Result<(bool, usize), BackendError> {
        Err(FREERDP_UNAVAILABLE)
    }

    fn disconnect(&mut self) {}
}

#[cfg(not(has_freerdp3))]
const FREERDP_UNAVAILABLE: BackendError = BackendError::new(
    WorkerErrorCode::NotYetImplemented,
    "worker built without libfreerdp3",
);
