use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    ptr::{self, NonNull},
    thread,
    time::Duration,
};

use rdp_use_protocol::{
    InputAction, MouseButton, TargetProvider,
    frame::rgba_len,
    ipc::{InputDelivery, InterruptionReason, MAX_FRAME_BYTES, WorkerErrorCode},
};

use crate::backend::{
    BackendError, ConnectParams, DisconnectInfo, RgbaFrame, TokenRequester, TransportBackend,
    channel_disabled,
};

const OK: c_int = 0;
const TLS_REQUIRED: c_int = 2;
const TLS_MISMATCH: c_int = 3;
const INVALID_FRAME: c_int = 4;
const DISCONNECTED: c_int = 5;
const DVC_NOT_CONNECTED: c_int = 6;
const DVC_TIMEOUT: c_int = 7;
const CLIPBOARD_DISABLED: c_int = 9;
const CLIPBOARD_ERROR: c_int = 10;
/// Mirrors the shim's `CLIP_MAX_TEXT_BYTES`.
const MAX_CLIPBOARD_TEXT_BYTES: usize = 512 * 1024;
const CLIPBOARD_TIMEOUT_MS: u32 = 5_000;

#[repr(C)]
struct NativeOptions {
    host: *const c_char,
    username: *const c_char,
    password: *const c_char,
    domain: *const c_char,
    pin: *const c_char,
    gateway: *const c_char,
    gateway_bearer: *const c_char,
    load_balance_info: *const c_char,
    aad_target_token: *const c_char,
    rdpw_content: *const c_char,
    bootstrap_drive_dir: *const c_char,
    max_frame_bytes: usize,
    port: u32,
    width: u32,
    height: u32,
    reduced_effects: c_int,
    clipboard: c_int,
}
#[repr(C)]
struct NativeResult {
    status: c_int,
    native_error: u32,
    width: u32,
    height: u32,
    observed_sha256: [c_char; 96],
}

type NativeTokenCallback =
    extern "C" fn(*mut c_void, *const c_char, *const c_char, *mut c_char, usize) -> c_int;

unsafe extern "C" {
    fn rdp_shim_connect(
        options: &NativeOptions,
        result: &mut NativeResult,
        token_cb: NativeTokenCallback,
        token_userdata: *mut c_void,
    ) -> *mut c_void;
    fn rdp_shim_capture_rgba(
        shim: NonNull<c_void>,
        buffer: extern "C" fn(*mut c_void, u32, u32) -> *mut u8,
        output: *mut c_void,
    ) -> c_int;
    fn rdp_shim_send_mouse(shim: NonNull<c_void>, flags: u16, x: u16, y: u16) -> c_int;
    fn rdp_shim_send_key(shim: NonNull<c_void>, scan: u32, down: c_int) -> c_int;
    fn rdp_shim_send_unicode(shim: NonNull<c_void>, unit: u16) -> c_int;
    fn rdp_shim_is_connected(shim: NonNull<c_void>) -> c_int;
    fn rdp_shim_disconnect_info(
        shim: NonNull<c_void>,
        error_info: *mut u32,
        last_error: *mut u32,
        detail: *mut c_char,
        detail_len: usize,
    );
    fn rdp_shim_dvc_epoch(shim: NonNull<c_void>, channel_name: *const c_char) -> u64;
    fn rdp_shim_dvc_sync_epoch(
        shim: NonNull<c_void>,
        channel_name: *const c_char,
        expected_epoch: u64,
        new_epoch: u64,
    );
    fn rdp_shim_dvc_call(
        shim: NonNull<c_void>,
        channel_name: *const c_char,
        req_json: *const u8,
        req_len: usize,
        out_buf: *mut u8,
        out_cap: usize,
        out_len: *mut usize,
        timeout_ms: u32,
    ) -> c_int;
    fn rdp_shim_clipboard_read(
        shim: NonNull<c_void>,
        out_buf: *mut u8,
        out_cap: usize,
        out_len: *mut usize,
        out_cached: *mut c_int,
        timeout_ms: u32,
    ) -> c_int;
    fn rdp_shim_clipboard_write(shim: NonNull<c_void>, utf8: *const u8, utf8_len: usize) -> c_int;
    fn rdp_shim_disconnect(shim: NonNull<c_void>);
}

const INVALID_GEOMETRY: BackendError = BackendError::new(
    WorkerErrorCode::InvalidFrameGeometry,
    "framebuffer dimensions exceed the worker limit or are zero",
);
const INVALID_AUTH: BackendError = BackendError::new(
    WorkerErrorCode::InvalidMessage,
    "worker connection credentials contain invalid text",
);
const INVALID_INPUT: BackendError = BackendError::new(
    WorkerErrorCode::InvalidMessage,
    "worker input contains unsupported keys, coordinates, scroll deltas, or waits",
);
const CLIPBOARD_TOO_LARGE: BackendError = BackendError::new(
    WorkerErrorCode::InvalidMessage,
    "clipboard text exceeds the worker limit",
);
const CLIPBOARD_NUL: BackendError = BackendError::new(
    WorkerErrorCode::InvalidMessage,
    "clipboard text must not contain NUL bytes",
);
const CLIPBOARD_FAILED: BackendError = BackendError::new(
    WorkerErrorCode::ClipboardFailed,
    "RDP clipboard channel could not complete the request",
);

#[derive(Default)]
pub(crate) struct FreeRdpBackend {
    connection: Option<Connection>,
}

struct Connection {
    shim: NonNull<c_void>,
    frame: RgbaFrame,
}

impl Drop for Connection {
    fn drop(&mut self) {
        // SAFETY: This object uniquely owns the native session and shuts down its pump.
        unsafe { rdp_shim_disconnect(self.shim) };
    }
}

impl TransportBackend for FreeRdpBackend {
    fn connect(
        &mut self,
        params: ConnectParams<'_>,
        request_token: &mut TokenRequester<'_>,
    ) -> Result<(u32, u32), BackendError> {
        let prefs = params.prefs;
        if prefs.width > u32::from(u16::MAX) || prefs.height > u32::from(u16::MAX) {
            return Err(INVALID_GEOMETRY);
        }
        frame_len(prefs.width, prefs.height)?;
        let bootstrap_drive = std::env::var("RDP_USE_BOOTSTRAP_DRIVE_DIR")
            .ok()
            .filter(|dir| !dir.trim().is_empty() && std::path::Path::new(dir).is_dir())
            .and_then(|dir| CString::new(dir).ok());
        let mut options = NativeOptions {
            host: ptr::null(),
            username: ptr::null(),
            password: ptr::null(),
            domain: ptr::null(),
            pin: ptr::null(),
            gateway: ptr::null(),
            gateway_bearer: ptr::null(),
            load_balance_info: ptr::null(),
            aad_target_token: ptr::null(),
            rdpw_content: ptr::null(),
            bootstrap_drive_dir: optional_ptr(bootstrap_drive.as_ref()),
            max_frame_bytes: MAX_FRAME_BYTES,
            port: 3389,
            width: prefs.width,
            height: prefs.height,
            reduced_effects: c_int::from(prefs.reduced_effects),
            clipboard: c_int::from(prefs.clipboard),
        };
        let connection = match params.target.provider() {
            TargetProvider::DirectRdp => {
                let auth = params.direct_auth.ok_or_else(|| {
                    BackendError::new(
                        WorkerErrorCode::ConnectionFailed,
                        "direct-rdp credentials are required",
                    )
                })?;
                let (host, port) = params
                    .target
                    .direct_rdp_endpoint()
                    .expect("a canonical direct target has an endpoint");
                let host = c_text(host)?;
                let username = c_text(&auth.username)?;
                let password = c_text(&auth.password)?;
                let domain = auth.domain.as_deref().map(c_text).transpose()?;
                let pin = params.tls_fingerprint.map(sha256_pin).transpose()?;
                options.host = host.as_ptr();
                options.port = u32::from(port);
                options.username = username.as_ptr();
                options.password = password.as_ptr();
                options.domain = optional_ptr(domain.as_ref());
                options.pin = optional_ptr(pin.as_ref());
                // SAFETY: Each non-null option points at a live C string until connect returns.
                unsafe { Connection::open(&options, request_token) }?
            }
            TargetProvider::AvdDevbox => {
                let auth = params.avd_auth.ok_or_else(|| {
                    BackendError::new(
                        WorkerErrorCode::ConnectionFailed,
                        "avd-devbox connection material is required",
                    )
                })?;
                let host = c_text(&auth.target_hostname)?;
                let gateway = c_text(&auth.gateway_hostname)?;
                let gateway_bearer = c_text(&auth.gateway_bearer)?;
                let load_balance_info = c_text(&auth.load_balance_info)?;
                let aad_target_token = auth.aad_target_token.as_deref().map(c_text).transpose()?;
                let rdpw_content = auth.rdpw_content.as_deref().map(c_text).transpose()?;
                let username = auth.username.as_deref().map(c_text).transpose()?;
                options.host = host.as_ptr();
                options.username = optional_ptr(username.as_ref());
                options.gateway = gateway.as_ptr();
                options.gateway_bearer = gateway_bearer.as_ptr();
                options.load_balance_info = load_balance_info.as_ptr();
                options.aad_target_token = optional_ptr(aad_target_token.as_ref());
                options.rdpw_content = optional_ptr(rdpw_content.as_ref());
                // SAFETY: Each non-null option points at a live C string until connect returns.
                unsafe { Connection::open(&options, request_token) }?
            }
        };
        let size = (connection.frame.width, connection.frame.height);
        self.connection = Some(connection);
        Ok(size)
    }

    fn capture_rgba(&mut self) -> Result<&RgbaFrame, BackendError> {
        let connection = self
            .connection
            .as_mut()
            .ok_or(BackendError::STALE_SESSION)?;
        let mut output = Capture {
            frame: &mut connection.frame,
            len: 0,
        };
        // SAFETY: The session is live and C calls reserve_frame synchronously before copying.
        let status = unsafe {
            rdp_shim_capture_rgba(
                connection.shim,
                reserve_frame,
                ptr::from_mut(&mut output).cast(),
            )
        };
        match status {
            OK => {
                // SAFETY: On success C has initialized all `len` reserved bytes.
                unsafe { output.frame.pixels.set_len(output.len) };
                Ok(&connection.frame)
            }
            DISCONNECTED => Err(connection.disconnect_error()),
            _ => Err(INVALID_GEOMETRY),
        }
    }

    fn send_input(&mut self, actions: &[InputAction]) -> Result<InputDelivery, BackendError> {
        let connection = self
            .connection
            .as_ref()
            .ok_or(BackendError::STALE_SESSION)?;
        connection.check_connected()?;
        let keys = connection.validate_input(actions)?;
        let mut keys = keys.into_iter();
        for action in actions {
            connection.send_action(action, &mut keys)?;
        }
        Ok(InputDelivery::HandedOff)
    }

    fn dvc_open(&self, channel: &str) -> Result<bool, BackendError> {
        let connection = self
            .connection
            .as_ref()
            .ok_or(BackendError::STALE_SESSION)?;
        connection.check_connected()?;
        let channel = CString::new(channel).map_err(|_| INVALID_AUTH)?;
        // SAFETY: connection.shim is live for the duration of self.connection.
        Ok(unsafe { rdp_shim_dvc_epoch(connection.shim, channel.as_ptr()) } != 0)
    }

    fn dvc_call(
        &mut self,
        channel: &str,
        mut request: rdp_use_protocol::dvc::DvcRequest,
    ) -> Result<rdp_use_protocol::dvc::DvcResponse, BackendError> {
        let connection = self
            .connection
            .as_ref()
            .ok_or(BackendError::STALE_SESSION)?;
        connection.check_connected()?;
        let channel_c = CString::new(channel).map_err(|_| INVALID_AUTH)?;
        // SAFETY: connection.shim is live for the duration of self.connection.
        let live_epoch = unsafe { rdp_shim_dvc_epoch(connection.shim, channel_c.as_ptr()) };
        if live_epoch == 0 {
            return Ok(channel_disabled(
                request,
                format!("companion DVC channel '{channel}' is not connected on this guest session"),
            ));
        }
        request.channel_epoch = live_epoch;
        let req_bytes = serde_json::to_vec(&request).map_err(|_| INVALID_AUTH)?;
        let mut out_buf = vec![0u8; rdp_use_protocol::dvc::MAX_DVC_FRAME_BYTES];
        let mut out_len = 0usize;
        // SAFETY: buffers are valid and owned by this stack frame for the duration of the call.
        let status = unsafe {
            rdp_shim_dvc_call(
                connection.shim,
                channel_c.as_ptr(),
                req_bytes.as_ptr(),
                req_bytes.len(),
                out_buf.as_mut_ptr(),
                out_buf.len(),
                &mut out_len,
                15_000,
            )
        };
        match status {
            OK => {
                let resp: rdp_use_protocol::dvc::DvcResponse =
                    serde_json::from_slice(&out_buf[..out_len]).map_err(|_| {
                        BackendError::new(
                            WorkerErrorCode::InvalidMessage,
                            "companion returned malformed DVC JSON response",
                        )
                    })?;
                // Host and guest track independent monotonic DVC channel epochs: a reconnect
                // leaves the guest ahead of a fresh worker, while a companion restart/upgrade
                // resets the guest to epoch 1 while the host slot is higher. Synchronize once
                // against the guest's current live epoch if the same open channel is still live.
                if let rdp_use_protocol::dvc::DvcPayload::Error {
                    code: rdp_use_protocol::dvc::DvcErrorCode::StaleEpoch,
                    ..
                } = &resp.payload
                    && resp.channel_epoch != 0
                    && resp.channel_epoch != live_epoch
                {
                    let synced_epoch = resp.channel_epoch;
                    // SAFETY: connection.shim is live for the duration of self.connection.
                    let still_same = unsafe {
                        rdp_shim_dvc_epoch(connection.shim, channel_c.as_ptr()) == live_epoch
                    };
                    if still_same {
                        // SAFETY: advances the cached slot epoch only if the same open channel is active.
                        unsafe {
                            rdp_shim_dvc_sync_epoch(
                                connection.shim,
                                channel_c.as_ptr(),
                                live_epoch,
                                synced_epoch,
                            );
                        }
                        request.channel_epoch = synced_epoch;
                        let retry_bytes = serde_json::to_vec(&request).map_err(|_| INVALID_AUTH)?;
                        let mut retry_len = 0usize;
                        let retry_status = unsafe {
                            rdp_shim_dvc_call(
                                connection.shim,
                                channel_c.as_ptr(),
                                retry_bytes.as_ptr(),
                                retry_bytes.len(),
                                out_buf.as_mut_ptr(),
                                out_buf.len(),
                                &mut retry_len,
                                15_000,
                            )
                        };
                        if retry_status == OK {
                            return serde_json::from_slice(&out_buf[..retry_len]).map_err(|_| {
                                BackendError::new(
                                    WorkerErrorCode::InvalidMessage,
                                    "companion returned malformed DVC JSON response",
                                )
                            });
                        }
                    }
                }
                Ok(resp)
            }
            DVC_NOT_CONNECTED => Ok(rdp_use_protocol::dvc::DvcResponse {
                version: rdp_use_protocol::dvc::DVC_PROTOCOL_VERSION,
                channel_epoch: live_epoch,
                request_id: request.request_id,
                payload: rdp_use_protocol::dvc::DvcPayload::Error {
                    code: rdp_use_protocol::dvc::DvcErrorCode::ChannelDisabled,
                    message: format!("companion DVC channel '{channel}' closed during request"),
                },
            }),
            DVC_TIMEOUT => Ok(rdp_use_protocol::dvc::DvcResponse {
                version: rdp_use_protocol::dvc::DVC_PROTOCOL_VERSION,
                channel_epoch: live_epoch,
                request_id: request.request_id,
                payload: rdp_use_protocol::dvc::DvcPayload::Error {
                    code: rdp_use_protocol::dvc::DvcErrorCode::IoError,
                    message: format!("companion DVC call on '{channel}' timed out"),
                },
            }),
            DISCONNECTED => Err(connection.disconnect_error()),
            _ => Ok(rdp_use_protocol::dvc::DvcResponse {
                version: rdp_use_protocol::dvc::DVC_PROTOCOL_VERSION,
                channel_epoch: live_epoch,
                request_id: request.request_id,
                payload: rdp_use_protocol::dvc::DvcPayload::Error {
                    code: rdp_use_protocol::dvc::DvcErrorCode::IoError,
                    message: format!("companion DVC transport error on '{channel}'"),
                },
            }),
        }
    }

    fn clipboard_read(&mut self) -> Result<(String, bool), BackendError> {
        let connection = self
            .connection
            .as_ref()
            .ok_or(BackendError::STALE_SESSION)?;
        let mut text = Vec::<u8>::with_capacity(MAX_CLIPBOARD_TEXT_BYTES);
        let mut len = 0usize;
        let mut cached: c_int = 0;
        // SAFETY: The session is live and the buffer has `capacity` writable bytes.
        let status = unsafe {
            rdp_shim_clipboard_read(
                connection.shim,
                text.as_mut_ptr(),
                text.capacity(),
                &mut len,
                &mut cached,
                CLIPBOARD_TIMEOUT_MS,
            )
        };
        match status {
            OK => {
                // SAFETY: On success C has initialized `len <= capacity` bytes.
                unsafe { text.set_len(len) };
                let text = String::from_utf8(text)
                    .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned());
                Ok((text, cached != 0))
            }
            DISCONNECTED => Err(connection.disconnect_error()),
            CLIPBOARD_DISABLED => Err(BackendError::CLIPBOARD_DISABLED),
            CLIPBOARD_ERROR => Err(CLIPBOARD_FAILED),
            _ => Err(CLIPBOARD_FAILED),
        }
    }

    fn clipboard_write(&mut self, text: &str) -> Result<(bool, usize), BackendError> {
        let connection = self
            .connection
            .as_ref()
            .ok_or(BackendError::STALE_SESSION)?;
        if text.len() > MAX_CLIPBOARD_TEXT_BYTES {
            return Err(CLIPBOARD_TOO_LARGE);
        }
        if text.as_bytes().contains(&0) {
            return Err(CLIPBOARD_NUL);
        }
        // SAFETY: The session is live and C copies the borrowed bytes before returning.
        let status =
            unsafe { rdp_shim_clipboard_write(connection.shim, text.as_ptr(), text.len()) };
        match status {
            OK => Ok((true, text.len())),
            DISCONNECTED => Err(connection.disconnect_error()),
            CLIPBOARD_DISABLED => Err(BackendError::CLIPBOARD_DISABLED),
            CLIPBOARD_ERROR => Err(CLIPBOARD_FAILED),
            _ => Err(CLIPBOARD_FAILED),
        }
    }

    fn disconnect(&mut self) {
        self.connection = None;
    }
}

fn optional_ptr(value: Option<&CString>) -> *const c_char {
    value.map_or(ptr::null(), |s| s.as_ptr())
}

fn c_text(value: &str) -> Result<CString, BackendError> {
    CString::new(value).map_err(|_| INVALID_AUTH)
}

fn sha256_pin(value: &str) -> Result<CString, BackendError> {
    let pin = value
        .get(..7)
        .filter(|prefix| prefix.eq_ignore_ascii_case("sha256:"))
        .map_or(value, |_| &value[7..]);
    let mut count = 0;
    let valid = pin.bytes().all(|byte| {
        let hex = byte.is_ascii_hexdigit();
        count += usize::from(hex);
        hex || byte == b':'
    });
    if valid && count == 64 {
        return c_text(pin);
    }
    Err(BackendError::new(
        WorkerErrorCode::TlsVerificationRequired,
        "direct-rdp requires a valid SHA-256 TLS certificate fingerprint pin",
    ))
}

fn frame_len(width: u32, height: u32) -> Result<usize, BackendError> {
    match rgba_len(width, height) {
        Ok(len) if len <= MAX_FRAME_BYTES => Ok(len),
        _ => Err(INVALID_GEOMETRY),
    }
}

struct Capture<'a> {
    frame: &'a mut RgbaFrame,
    len: usize,
}

extern "C" fn reserve_frame(output: *mut c_void, width: u32, height: u32) -> *mut u8 {
    let Ok(len) = frame_len(width, height) else {
        return ptr::null_mut();
    };
    // SAFETY: Only rdp_shim_capture_rgba calls this function; output points to its live Capture.
    let capture = unsafe { &mut *output.cast::<Capture<'_>>() };
    capture.frame.pixels.clear();
    if capture.frame.pixels.try_reserve_exact(len).is_err() {
        return ptr::null_mut();
    }
    capture.frame.width = width;
    capture.frame.height = height;
    capture.len = len;
    capture.frame.pixels.as_mut_ptr()
}

extern "C" fn request_aad_token(
    userdata: *mut c_void,
    scope: *const c_char,
    req_cnf: *const c_char,
    out_token: *mut c_char,
    out_len: usize,
) -> c_int {
    // SAFETY: The shim supplies NUL-terminated strings and calls us synchronously
    // with a pointer to the requester reference held in Connection::open.
    let (scope, req_cnf, request_token) = unsafe {
        (
            CStr::from_ptr(scope).to_str(),
            CStr::from_ptr(req_cnf).to_str(),
            &mut *userdata.cast::<&mut TokenRequester<'_>>(),
        )
    };
    let (Ok(scope), Ok(req_cnf)) = (scope, req_cnf) else {
        return -1;
    };
    let Ok(token) = request_token(scope, req_cnf) else {
        return -1;
    };
    let token = token.as_bytes();
    if token.is_empty() || token.len() >= out_len || token.contains(&0) {
        return -1;
    }
    // SAFETY: The shim's output buffer is disjoint from the token and has room for the NUL.
    unsafe {
        ptr::copy_nonoverlapping(token.as_ptr(), out_token.cast(), token.len());
        out_token.add(token.len()).write(0);
    }
    0
}

impl Connection {
    // All non-null string pointers in options must remain valid for the synchronous handshake.
    unsafe fn open(
        options: &NativeOptions,
        mut request_token: &mut TokenRequester<'_>,
    ) -> Result<Self, BackendError> {
        let mut result = NativeResult {
            status: 0,
            native_error: 0,
            width: 0,
            height: 0,
            observed_sha256: [0; 96],
        };
        // SAFETY: The caller owns the strings, and C does not retain result or userdata
        // or invoke the callback after the synchronous handshake.
        let shim = unsafe {
            rdp_shim_connect(
                options,
                &mut result,
                request_aad_token,
                ptr::from_mut(&mut request_token).cast(),
            )
        };
        if let Some(shim) = NonNull::new(shim) {
            return Ok(Self {
                shim,
                frame: RgbaFrame {
                    width: result.width,
                    height: result.height,
                    pixels: Vec::new(),
                },
            });
        }
        match result.status {
            TLS_REQUIRED => {
                // SAFETY: The shim writes the fingerprint with snprintf into a zeroed array.
                let observed = unsafe { CStr::from_ptr(result.observed_sha256.as_ptr()) };
                let mut err = BackendError::new(
                    WorkerErrorCode::TlsVerificationRequired,
                    "direct-rdp requires a SHA-256 TLS certificate fingerprint pin",
                );
                if !observed.is_empty() {
                    err.message = format!(
                        "{} (observed sha256: {})",
                        err.message,
                        observed.to_string_lossy()
                    )
                    .into();
                }
                Err(err)
            }
            TLS_MISMATCH => Err(BackendError::new(
                WorkerErrorCode::TlsFingerprintMismatch,
                "direct-rdp TLS certificate does not match its SHA-256 pin",
            )),
            INVALID_FRAME => Err(INVALID_GEOMETRY),
            _ => Err(BackendError {
                code: WorkerErrorCode::ConnectionFailed,
                message: format!("FreeRDP connection failed (0x{:08x})", result.native_error)
                    .into(),
                disconnect: None,
            }),
        }
    }

    fn check_connected(&self) -> Result<(), BackendError> {
        // SAFETY: self owns the session, which remains allocated even if the pump has stopped.
        if unsafe { rdp_shim_is_connected(self.shim) } != 0 {
            Ok(())
        } else {
            Err(self.disconnect_error())
        }
    }

    fn disconnect_error(&self) -> BackendError {
        let mut error_info = 0u32;
        let mut last_error = 0u32;
        let mut buf = [0 as c_char; 256];
        // SAFETY: self.shim is allocated for the lifetime of Connection; pointers are valid stack locals.
        unsafe {
            rdp_shim_disconnect_info(
                self.shim,
                &mut error_info,
                &mut last_error,
                buf.as_mut_ptr(),
                buf.len(),
            );
        }
        // SAFETY: rdp_shim_disconnect_info always NUL-terminates buf.
        let detail = unsafe { CStr::from_ptr(buf.as_ptr()) }
            .to_string_lossy()
            .trim()
            .to_owned();
        let detail = if detail.is_empty() {
            if error_info != 0 {
                format!("remote RDP disconnected (error_info=0x{error_info:08x})")
            } else if last_error != 0 {
                format!("remote RDP disconnected (last_error=0x{last_error:08x})")
            } else {
                "remote RDP connection closed".to_owned()
            }
        } else {
            detail
        };
        let reason = classify_disconnect(error_info);
        BackendError::disconnected(DisconnectInfo {
            reason,
            detail,
            error_info: (error_info != 0).then_some(error_info),
        })
    }

    fn validate_input(&self, actions: &[InputAction]) -> Result<Vec<KeyChord>, BackendError> {
        let mut keys = Vec::new();
        let mut wait_ms = 0_u64;
        let in_bounds = |x, y| x < self.frame.width && y < self.frame.height;
        for action in actions {
            match *action {
                InputAction::Click { x, y, .. } | InputAction::DoubleClick { x, y, .. }
                    if !in_bounds(x, y) =>
                {
                    return Err(INVALID_INPUT);
                }
                InputAction::Drag {
                    from_x,
                    from_y,
                    to_x,
                    to_y,
                    ..
                } if !in_bounds(from_x, from_y) || !in_bounds(to_x, to_y) => {
                    return Err(INVALID_INPUT);
                }
                InputAction::Scroll {
                    x,
                    y,
                    delta_x,
                    delta_y,
                } if !in_bounds(x, y)
                    || delta_x.unsigned_abs() > MAX_WHEEL_DELTA
                    || delta_y.unsigned_abs() > MAX_WHEEL_DELTA =>
                {
                    return Err(INVALID_INPUT);
                }
                InputAction::Key { ref key } => {
                    keys.push(KeyChord::parse(key).ok_or(INVALID_INPUT)?)
                }
                InputAction::Wait { ms } => {
                    wait_ms = wait_ms.saturating_add(ms);
                    if wait_ms > 5_000 {
                        return Err(INVALID_INPUT);
                    }
                }
                _ => (),
            }
        }
        Ok(keys)
    }

    fn send_action(
        &self,
        action: &InputAction,
        keys: &mut impl Iterator<Item = KeyChord>,
    ) -> Result<(), BackendError> {
        match *action {
            InputAction::Click { x, y, button } | InputAction::DoubleClick { x, y, button } => {
                let flags = button_flag(button);
                let clicks = if matches!(action, InputAction::DoubleClick { .. }) {
                    2
                } else {
                    1
                };
                for _ in 0..clicks {
                    self.mouse(flags | POINTER_DOWN, x, y)?;
                    self.mouse(flags, x, y)?;
                }
            }
            InputAction::Drag {
                from_x,
                from_y,
                to_x,
                to_y,
                button,
            } => {
                let flags = button_flag(button);
                self.mouse(flags | POINTER_DOWN, from_x, from_y)?;
                self.mouse(POINTER_MOVE, to_x, to_y)?;
                self.mouse(flags, to_x, to_y)?;
            }
            InputAction::Scroll {
                x,
                y,
                delta_x,
                delta_y,
            } => {
                self.mouse(POINTER_MOVE, x, y)?;
                self.wheel(POINTER_HWHEEL, delta_x, x, y)?;
                self.wheel(POINTER_WHEEL, -delta_y, x, y)?;
            }
            InputAction::Key { .. } => {
                let chord = keys.next().expect("every key action was validated");
                let scan_codes = &chord.codes[..chord.len];
                for &scan in scan_codes {
                    self.key(scan, true)?;
                }
                for &scan in scan_codes.iter().rev() {
                    self.key(scan, false)?;
                }
            }
            InputAction::Type { ref text } => {
                for unit in text.encode_utf16() {
                    // SAFETY: self owns the input session and each u16 is a valid UTF-16 unit.
                    self.connected(unsafe { rdp_shim_send_unicode(self.shim, unit) })?;
                }
            }
            InputAction::Wait { ms } => {
                thread::sleep(Duration::from_millis(ms));
                self.check_connected()?;
            }
        }
        Ok(())
    }

    fn mouse(&self, flags: u16, x: u32, y: u32) -> Result<(), BackendError> {
        // SAFETY: self owns the live session and validated coordinates fit in u16.
        self.connected(unsafe { rdp_shim_send_mouse(self.shim, flags, x as u16, y as u16) })
    }

    fn wheel(&self, axis: u16, mut delta: i32, x: u32, y: u32) -> Result<(), BackendError> {
        while delta != 0 {
            let part = delta.clamp(-255, 255);
            self.mouse(axis | ((part as u16) & 0x01ff), x, y)?;
            delta -= part;
        }
        Ok(())
    }

    fn key(&self, scan: u32, down: bool) -> Result<(), BackendError> {
        // SAFETY: self owns the input session and scan is a Windows set 1 scan code.
        self.connected(unsafe { rdp_shim_send_key(self.shim, scan, c_int::from(down)) })
    }

    fn connected(&self, ok: c_int) -> Result<(), BackendError> {
        if ok != 0 {
            Ok(())
        } else {
            Err(self.disconnect_error())
        }
    }
}

fn classify_disconnect(error_info: u32) -> InterruptionReason {
    match error_info {
        // ERRINFO_DISCONNECTED_BY_OTHER_CONNECTION
        0x0000_0005 => InterruptionReason::Preempted,
        // ERRINFO_RPC_INITIATED_DISCONNECT | ERRINFO_RPC_INITIATED_LOGOFF |
        // ERRINFO_RPC_INITIATED_DISCONNECT_BY_USER | ERRINFO_LOGOFF_BY_USER
        0x0000_0001 | 0x0000_0002 | 0x0000_000B | 0x0000_000C => InterruptionReason::LoggedOff,
        // ERRINFO_SERVER_DENIED_CONNECTION | ERRINFO_SERVER_INSUFFICIENT_PRIVILEGES |
        // ERRINFO_SERVER_FRESH_CREDENTIALS_REQUIRED | ERRINFO_LICENSE_NO_REMOTE_CONNECTIONS
        0x0000_0007 | 0x0000_0009 | 0x0000_000A | 0x0000_010A => InterruptionReason::AuthFailed,
        _ => InterruptionReason::Disconnected,
    }
}

const MAX_WHEEL_DELTA: u32 = 32_767;
const POINTER_WHEEL: u16 = 0x0200;
const POINTER_HWHEEL: u16 = 0x0400;
const POINTER_MOVE: u16 = 0x0800;
const POINTER_DOWN: u16 = 0x8000;

fn button_flag(button: MouseButton) -> u16 {
    match button {
        MouseButton::Left => 0x1000,
        MouseButton::Right => 0x2000,
        MouseButton::Middle => 0x4000,
    }
}

struct KeyChord {
    codes: [u32; 5],
    len: usize,
}

impl KeyChord {
    fn parse(key: &str) -> Option<Self> {
        let mut chord = Self {
            codes: [0; 5],
            len: 0,
        };
        let mut parts = key.split('+').peekable();
        while let Some(part) = parts.next() {
            let part = part.trim();
            let scan = if parts.peek().is_some() {
                modifier(part)
            } else {
                scan_code(part)
            }?;
            if chord.len == chord.codes.len() || chord.codes[..chord.len].contains(&scan) {
                return None;
            }
            chord.codes[chord.len] = scan;
            chord.len += 1;
        }
        Some(chord)
    }
}

fn modifier(key: &str) -> Option<u32> {
    const MODIFIERS: &[(&str, u32)] = &[
        ("ctrl", 0x1d),
        ("control", 0x1d),
        ("shift", 0x2a),
        ("alt", 0x38),
        ("meta", 0x15b),
        ("win", 0x15b),
        ("windows", 0x15b),
        ("super", 0x15b),
    ];
    named_scan_code(key, MODIFIERS)
}

fn scan_code(key: &str) -> Option<u32> {
    const LETTERS: [u32; 26] = [
        0x1e, 0x30, 0x2e, 0x20, 0x12, 0x21, 0x22, 0x23, 0x17, 0x24, 0x25, 0x26, 0x32, 0x31, 0x18,
        0x19, 0x10, 0x13, 0x1f, 0x14, 0x16, 0x2f, 0x11, 0x2d, 0x15, 0x2c,
    ];
    const NAMED: &[(&str, u32)] = &[
        ("escape", 0x01),
        ("esc", 0x01),
        ("backspace", 0x0e),
        ("tab", 0x0f),
        ("enter", 0x1c),
        ("return", 0x1c),
        ("space", 0x39),
        ("capslock", 0x3a),
        ("home", 0x147),
        ("end", 0x14f),
        ("pageup", 0x149),
        ("pagedown", 0x151),
        ("left", 0x14b),
        ("arrowleft", 0x14b),
        ("right", 0x14d),
        ("arrowright", 0x14d),
        ("up", 0x148),
        ("arrowup", 0x148),
        ("down", 0x150),
        ("arrowdown", 0x150),
        ("insert", 0x152),
        ("delete", 0x153),
        ("del", 0x153),
        ("contextmenu", 0x15d),
        ("numlock", 0x145),
        ("scrolllock", 0x46),
    ];
    match key.as_bytes() {
        [letter] if letter.is_ascii_alphabetic() => {
            Some(LETTERS[(letter.to_ascii_lowercase() - b'a') as usize])
        }
        [digit @ b'1'..=b'9'] => Some(u32::from(*digit - b'1') + 0x02),
        [b'0'] => Some(0x0b),
        [b'-'] => Some(0x0c),
        [b'='] => Some(0x0d),
        [b'['] => Some(0x1a),
        [b']'] => Some(0x1b),
        [b';'] => Some(0x27),
        [b'\''] => Some(0x28),
        [b'`'] => Some(0x29),
        [b'\\'] => Some(0x2b),
        [b','] => Some(0x33),
        [b'.'] => Some(0x34),
        [b'/'] => Some(0x35),
        [b'f' | b'F', b'1', b'0'] => Some(0x44),
        [b'f' | b'F', b'1', b'1'] => Some(0x57),
        [b'f' | b'F', b'1', b'2'] => Some(0x58),
        [b'f' | b'F', digit @ b'1'..=b'9'] => Some(u32::from(*digit - b'1') + 0x3b),
        _ => modifier(key).or_else(|| named_scan_code(key, NAMED)),
    }
}

fn named_scan_code(key: &str, codes: &[(&str, u32)]) -> Option<u32> {
    codes
        .iter()
        .find_map(|&(name, code)| key.eq_ignore_ascii_case(name).then_some(code))
}
