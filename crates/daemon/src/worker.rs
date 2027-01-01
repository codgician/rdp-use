use std::{
    ffi::OsString,
    io::{self, BufReader, BufWriter},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    thread,
    time::{Duration, Instant},
};

use rdp_use_protocol::{
    CanonicalTarget, ConnectionPrefs, InputAction,
    ipc::{
        AvdConnectAuth, DirectRdpAuth, Fingerprint, IPC_VERSION, InputDelivery, InterruptionReason,
        MAX_IPC_MESSAGE_BYTES, MAX_IPC_REQUEST_BYTES, WorkerErrorCode, WorkerRequest,
        WorkerResponse, read_message, write_message,
    },
};
use thiserror::Error;
use uuid::Uuid;

use crate::avd::{self, AvdError, RdpTokenVault};

/// Covers launching the worker, before it is asked for anything. macOS can take more than 5 s
/// for the first start of a program that was just built or installed.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(30);
const REPLY_TIMEOUT: Duration = Duration::from_secs(5);
const DVC_REPLY_TIMEOUT: Duration = Duration::from_secs(20);
/// Exceeds the worker's 5 s guest clipboard fetch so its fallback reply arrives.
const CLIPBOARD_REPLY_TIMEOUT: Duration = Duration::from_secs(10);
const AVD_CONNECT_TIMEOUT: Duration = Duration::from_secs(90);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Debug, Clone)]
pub struct WorkerConfig {
    pub binary: PathBuf,
    pub args: Vec<OsString>,
    pub bootstrap_drive_dir: Option<PathBuf>,
}

impl Default for WorkerConfig {
    fn default() -> Self {
        let binary = std::env::var_os("RDP_USE_WORKER_BIN").map_or_else(
            || {
                let name = format!("rdp-worker{}", std::env::consts::EXE_SUFFIX);
                std::env::current_exe()
                    .ok()
                    .map(|path| path.with_file_name(&name))
                    .filter(|path| path.is_file())
                    .unwrap_or_else(|| PathBuf::from(name))
            },
            PathBuf::from,
        );
        let bootstrap_drive_dir = std::env::var_os("RDP_USE_BOOTSTRAP_DRIVE_DIR")
            .map(PathBuf::from)
            .filter(|dir| dir.is_dir())
            .or_else(|| {
                std::env::current_exe()
                    .ok()
                    .and_then(|exe| {
                        exe.parent()?
                            .parent()
                            .map(|root| root.join("share/rdp-use/companion"))
                    })
                    .filter(|dir| dir.is_dir())
            });
        Self {
            binary,
            args: Vec::new(),
            bootstrap_drive_dir,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct DisconnectCause {
    pub reason: InterruptionReason,
    pub detail: String,
}

impl DisconnectCause {
    pub(crate) fn is_retryable(&self) -> bool {
        matches!(self.reason, InterruptionReason::Disconnected)
    }
}

#[derive(Debug, Error)]
pub(crate) enum WorkerError {
    #[error("could not start the RDP worker: {0}")]
    Start(#[from] io::Error),
    #[error("the RDP worker disconnected")]
    Disconnected,
    #[error("{detail}")]
    RemoteInterrupted {
        reason: InterruptionReason,
        detail: String,
    },
    #[error("the RDP worker did not reply before the deadline")]
    Timeout,
    #[error("the RDP worker sent an unexpected IPC response")]
    Protocol,
    #[error("the RDP worker uses IPC version {0}, expected {expected}", expected = IPC_VERSION)]
    Version(u32),
    #[error("the RDP worker rejected the request ({0:?}: {1})")]
    Rejected(WorkerErrorCode, String),
    /// Carries the certificate's fingerprint, which the message leaves out because
    /// agents can read it.
    #[error("the server's certificate is not one that this host or a person trusts")]
    UntrustedCertificate(String),
    #[error(transparent)]
    Token(#[from] AvdError),
}

impl WorkerError {
    pub(crate) fn interrupted(&self) -> bool {
        !matches!(self, Self::Rejected(code, _) if *code != WorkerErrorCode::StaleSession)
    }

    pub(crate) fn disconnect_cause(&self) -> DisconnectCause {
        match self {
            Self::RemoteInterrupted { reason, detail } => DisconnectCause {
                reason: *reason,
                detail: detail.clone(),
            },
            Self::Timeout => DisconnectCause {
                reason: InterruptionReason::Disconnected,
                detail: "worker IPC reply timed out".to_owned(),
            },
            Self::Protocol => DisconnectCause {
                reason: InterruptionReason::Disconnected,
                detail: "worker IPC protocol mismatch".to_owned(),
            },
            Self::Disconnected => DisconnectCause {
                reason: InterruptionReason::Disconnected,
                detail: "worker process exited unexpectedly".to_owned(),
            },
            Self::Rejected(_, message) => DisconnectCause {
                reason: InterruptionReason::Disconnected,
                detail: message.clone(),
            },
            Self::Token(error) => DisconnectCause {
                reason: InterruptionReason::AuthFailed,
                detail: error.to_string(),
            },
            other => DisconnectCause {
                reason: InterruptionReason::Disconnected,
                detail: other.to_string(),
            },
        }
    }
}

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub(crate) struct WorkerFrame {
    pub width: u32,
    pub height: u32,
    pub rgba_base64: String,
}

pub(crate) struct ConnectAuth {
    pub tls_fingerprint: Option<Fingerprint>,
    pub direct_auth: Option<DirectRdpAuth>,
    pub avd_auth: Option<AvdConnectAuth>,
}

pub(crate) struct Worker {
    child: ChildGuard,
    requests: SyncSender<WorkerRequest>,
    replies: Receiver<WorkerResponse>,
    ended: Arc<AtomicBool>,
    id: String,
    generation: u64,
    next_request: u64,
}

impl Worker {
    pub(crate) fn connect(
        config: &WorkerConfig,
        target: CanonicalTarget,
        generation: u64,
        prefs: ConnectionPrefs,
        auth: ConnectAuth,
        token_vault: Option<&RdpTokenVault>,
        on_end: impl FnOnce() + Send + 'static,
    ) -> Result<(Self, u32, u32), WorkerError> {
        let mut worker = Self::spawn(config, generation, on_end)?;
        let timeout = if auth.avd_auth.is_some() {
            AVD_CONNECT_TIMEOUT
        } else {
            REPLY_TIMEOUT
        };
        let deadline = Instant::now() + timeout;
        let request_id =
            worker.begin(
                |request_id, session_id, generation| WorkerRequest::Connect {
                    version: IPC_VERSION,
                    request_id,
                    session_id,
                    generation,
                    target,
                    prefs,
                    tls_fingerprint: auth.tls_fingerprint,
                    direct_auth: auth.direct_auth,
                    avd_auth: auth.avd_auth,
                },
            )?;
        let mut token_failure = None;
        loop {
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .ok_or(WorkerError::Timeout)?;
            let response = worker.receive(remaining)?;
            if let WorkerResponse::TokenRequest {
                request_id,
                session_id,
                generation,
                scope,
                req_cnf,
            } = response
            {
                if session_id != worker.id || generation != worker.generation {
                    return Err(WorkerError::Protocol);
                }
                let result = token_vault
                    .ok_or(AvdError::MissingRefreshToken)
                    .and_then(|vault| avd::block_on(vault.redeem_aad_pop_token(&scope, &req_cnf)));
                let (token, error) = match result {
                    Ok(token) => {
                        token_failure = None;
                        (Some(token), None)
                    }
                    Err(error) => {
                        let message = error.to_string();
                        token_failure = Some(error);
                        (None, Some(message))
                    }
                };
                worker
                    .requests
                    .send(WorkerRequest::TokenResponse {
                        request_id,
                        token,
                        error,
                    })
                    .map_err(|_| WorkerError::Disconnected)?;
                continue;
            }
            return match (worker.complete(response, request_id), token_failure) {
                (Ok(WorkerResponse::Connected { width, height, .. }), _) => {
                    Ok((worker, width, height))
                }
                (Err(WorkerError::Rejected(_, _)), Some(error)) => Err(WorkerError::Token(error)),
                (Err(error), _) => Err(error),
                (Ok(_), _) => Err(WorkerError::Protocol),
            };
        }
    }

    fn spawn(
        config: &WorkerConfig,
        generation: u64,
        on_end: impl FnOnce() + Send + 'static,
    ) -> Result<Self, WorkerError> {
        let mut cmd = Command::new(&config.binary);
        cmd.args(&config.args)
            .env_remove("RDP_USE_TOKEN")
            .env_remove("RDP_USE_AGENT_TOKEN")
            .env_remove("RDP_USE_AGENT_TARGETS")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        if let Some(dir) = &config.bootstrap_drive_dir {
            cmd.env("RDP_USE_BOOTSTRAP_DRIVE_DIR", dir);
        } else {
            cmd.env_remove("RDP_USE_BOOTSTRAP_DRIVE_DIR");
        }
        let mut child = ChildGuard(cmd.spawn()?);
        let stdin = child.0.stdin.take().ok_or(WorkerError::Protocol)?;
        let stdout = child.0.stdout.take().ok_or(WorkerError::Protocol)?;
        let (requests, incoming) = sync_channel(1);
        let (outgoing, replies) = sync_channel(1);
        let ended = Arc::new(AtomicBool::new(false));
        let reader_ended = Arc::clone(&ended);

        thread::Builder::new()
            .name("rdp-ipc-reader".into())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                loop {
                    match read_message(&mut reader, MAX_IPC_MESSAGE_BYTES) {
                        Ok(Some(response)) => {
                            if outgoing.send(response).is_err() {
                                break;
                            }
                        }
                        Ok(None) => break,
                        Err(error) => {
                            eprintln!("rdp-ipc-reader error: {error}");
                            break;
                        }
                    }
                }
                reader_ended.store(true, Ordering::Release);
                drop(outgoing);
                on_end();
            })?;
        thread::Builder::new()
            .name("rdp-ipc-writer".into())
            .spawn(move || {
                let mut writer = BufWriter::new(stdin);
                while let Ok(request) = incoming.recv() {
                    if write_message(&mut writer, &request, MAX_IPC_REQUEST_BYTES).is_err()
                        || matches!(request, WorkerRequest::Shutdown { .. })
                    {
                        break;
                    }
                }
            })?;

        let worker = Self {
            child,
            requests,
            replies,
            ended,
            id: Uuid::new_v4().to_string(),
            generation,
            next_request: 1,
        };
        match worker.receive(STARTUP_TIMEOUT)? {
            WorkerResponse::Hello { handshake } if handshake.version == IPC_VERSION => Ok(worker),
            WorkerResponse::Hello { handshake } => Err(WorkerError::Version(handshake.version)),
            _ => Err(WorkerError::Protocol),
        }
    }

    pub(crate) fn ended(&self) -> bool {
        self.ended.load(Ordering::Acquire)
    }

    pub(crate) fn observe(&mut self) -> Result<WorkerFrame, WorkerError> {
        match self.exchange_with_timeout(REPLY_TIMEOUT, |request_id, session_id, generation| {
            WorkerRequest::Observe {
                request_id,
                session_id,
                generation,
            }
        })? {
            WorkerResponse::Frame {
                width,
                height,
                rgba_base64,
                ..
            } => Ok(WorkerFrame {
                width,
                height,
                rgba_base64,
            }),
            WorkerResponse::Interrupted { reason, detail, .. } => {
                Err(WorkerError::RemoteInterrupted {
                    reason,
                    detail: detail.unwrap_or_else(|| "remote RDP connection closed".to_owned()),
                })
            }
            _ => Err(WorkerError::Protocol),
        }
    }

    pub(crate) fn send_input(
        &mut self,
        actions: Vec<InputAction>,
    ) -> Result<InputDelivery, WorkerError> {
        let extra_wait_ms: u64 = actions
            .iter()
            .filter_map(|action| match action {
                InputAction::Wait { ms } => Some(*ms),
                _ => None,
            })
            .fold(0u64, u64::saturating_add);
        let timeout = REPLY_TIMEOUT.saturating_add(Duration::from_millis(extra_wait_ms));
        match self.exchange_with_timeout(timeout, |request_id, session_id, generation| {
            WorkerRequest::SendInput {
                request_id,
                session_id,
                generation,
                actions,
            }
        })? {
            WorkerResponse::InputAck {
                queued_vs_handed_off,
                ..
            } => Ok(queued_vs_handed_off),
            WorkerResponse::Interrupted { reason, detail, .. } => {
                Err(WorkerError::RemoteInterrupted {
                    reason,
                    detail: detail.unwrap_or_else(|| "remote RDP connection closed".to_owned()),
                })
            }
            _ => Err(WorkerError::Protocol),
        }
    }

    pub(crate) fn dvc_call(
        &mut self,
        request: rdp_use_protocol::dvc::DvcRequest,
    ) -> Result<rdp_use_protocol::dvc::DvcResponse, WorkerError> {
        let channel = request.op.channel().to_owned();
        match self.exchange_with_timeout(
            DVC_REPLY_TIMEOUT,
            |request_id, session_id, generation| WorkerRequest::DvcCall {
                request_id,
                session_id,
                generation,
                channel,
                request,
            },
        )? {
            WorkerResponse::DvcReply { response, .. } => Ok(response),
            WorkerResponse::Interrupted { reason, detail, .. } => {
                Err(WorkerError::RemoteInterrupted {
                    reason,
                    detail: detail.unwrap_or_else(|| "remote RDP connection closed".to_owned()),
                })
            }
            _ => Err(WorkerError::Protocol),
        }
    }

    /// Whether the guest holds `channel` open. The worker answers without asking the guest.
    pub(crate) fn dvc_open(&mut self, channel: &str) -> Result<bool, WorkerError> {
        match self.exchange_with_timeout(REPLY_TIMEOUT, |request_id, session_id, generation| {
            WorkerRequest::DvcStatus {
                request_id,
                session_id,
                generation,
                channel: channel.to_owned(),
            }
        })? {
            WorkerResponse::DvcStatus { open, .. } => Ok(open),
            _ => Err(WorkerError::Protocol),
        }
    }

    /// Returns the guest clipboard text and whether it came from the worker cache.
    pub(crate) fn clipboard_read(&mut self) -> Result<(String, bool), WorkerError> {
        match self.exchange_with_timeout(
            CLIPBOARD_REPLY_TIMEOUT,
            |request_id, session_id, generation| WorkerRequest::ClipboardRead {
                request_id,
                session_id,
                generation,
            },
        )? {
            WorkerResponse::ClipboardText { text, cached, .. } => Ok((text, cached)),
            WorkerResponse::Interrupted { reason, detail, .. } => {
                Err(WorkerError::RemoteInterrupted {
                    reason,
                    detail: detail.unwrap_or_else(|| "remote RDP connection closed".to_owned()),
                })
            }
            _ => Err(WorkerError::Protocol),
        }
    }

    /// Announces text to the guest clipboard; returns whether it was announced and its size.
    pub(crate) fn clipboard_write(&mut self, text: String) -> Result<(bool, usize), WorkerError> {
        match self.exchange(
            |request_id, session_id, generation| WorkerRequest::ClipboardWrite {
                request_id,
                session_id,
                generation,
                text,
            },
        )? {
            WorkerResponse::ClipboardAck {
                announced, bytes, ..
            } => Ok((announced, bytes)),
            WorkerResponse::Interrupted { reason, detail, .. } => {
                Err(WorkerError::RemoteInterrupted {
                    reason,
                    detail: detail.unwrap_or_else(|| "remote RDP connection closed".to_owned()),
                })
            }
            _ => Err(WorkerError::Protocol),
        }
    }

    pub(crate) fn close(mut self) {
        if self.ended() {
            return;
        }
        let disconnected =
            self.exchange(
                |request_id, session_id, generation| WorkerRequest::Disconnect {
                    request_id,
                    session_id,
                    generation,
                },
            );
        if !matches!(disconnected, Ok(WorkerResponse::Interrupted { .. })) {
            return;
        }
        // Shutdown has no reply. Wait briefly for normal exit before the guard kills a hung worker.
        let _ = self.requests.send(WorkerRequest::Shutdown {
            request_id: self.next_request,
        });
        let deadline = Instant::now() + SHUTDOWN_TIMEOUT;
        while matches!(self.child.0.try_wait(), Ok(None)) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn receive(&self, timeout: Duration) -> Result<WorkerResponse, WorkerError> {
        use std::sync::mpsc::RecvTimeoutError;
        self.replies
            .recv_timeout(timeout)
            .map_err(|error| match error {
                RecvTimeoutError::Timeout => WorkerError::Timeout,
                RecvTimeoutError::Disconnected => WorkerError::Disconnected,
            })
    }

    fn exchange(
        &mut self,
        request: impl FnOnce(u64, String, u64) -> WorkerRequest,
    ) -> Result<WorkerResponse, WorkerError> {
        self.exchange_with_timeout(REPLY_TIMEOUT, request)
    }

    fn exchange_with_timeout(
        &mut self,
        timeout: Duration,
        request: impl FnOnce(u64, String, u64) -> WorkerRequest,
    ) -> Result<WorkerResponse, WorkerError> {
        let request_id = self.begin(request)?;
        self.complete(self.receive(timeout)?, request_id)
    }

    fn begin(
        &mut self,
        request: impl FnOnce(u64, String, u64) -> WorkerRequest,
    ) -> Result<u64, WorkerError> {
        if self.ended() {
            return Err(WorkerError::Disconnected);
        }
        let request_id = self.next_request;
        self.next_request += 1;
        self.requests
            .send(request(request_id, self.id.clone(), self.generation))
            .map_err(|_| WorkerError::Disconnected)?;
        Ok(request_id)
    }

    fn complete(
        &self,
        response: WorkerResponse,
        request_id: u64,
    ) -> Result<WorkerResponse, WorkerError> {
        let (response_id, session_id, generation) = match &response {
            WorkerResponse::Connected {
                request_id,
                session_id,
                generation,
                ..
            }
            | WorkerResponse::Frame {
                request_id,
                session_id,
                generation,
                ..
            }
            | WorkerResponse::InputAck {
                request_id,
                session_id,
                generation,
                ..
            }
            | WorkerResponse::DvcReply {
                request_id,
                session_id,
                generation,
                ..
            }
            | WorkerResponse::DvcStatus {
                request_id,
                session_id,
                generation,
                ..
            }
            | WorkerResponse::ClipboardText {
                request_id,
                session_id,
                generation,
                ..
            }
            | WorkerResponse::ClipboardAck {
                request_id,
                session_id,
                generation,
                ..
            }
            | WorkerResponse::Interrupted {
                request_id,
                session_id,
                generation,
                ..
            } => (*request_id, session_id, *generation),
            WorkerResponse::Error {
                request_id: Some(request_id),
                session_id: Some(session_id),
                generation: Some(generation),
                ..
            } => (*request_id, session_id, *generation),
            _ => return Err(WorkerError::Protocol),
        };
        if response_id != request_id || session_id != &self.id || generation != self.generation {
            return Err(WorkerError::Protocol);
        }
        match response {
            WorkerResponse::Error {
                certificate_sha256: Some(sha256),
                ..
            } => Err(WorkerError::UntrustedCertificate(sha256)),
            WorkerResponse::Error { code, message, .. } => {
                Err(WorkerError::Rejected(code, message))
            }
            _ => Ok(response),
        }
    }
}
