use std::{
    env,
    ffi::OsString,
    io::{self, BufRead, BufWriter, Write},
    path::PathBuf,
    process::ExitCode,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use rdp_use_protocol::ipc::{
    IPC_VERSION, InterruptionReason, MAX_FRAME_BYTES, MAX_IPC_MESSAGE_BYTES, MAX_IPC_REQUEST_BYTES,
    WorkerErrorCode, WorkerHandshake, WorkerRequest, WorkerResponse, read_message, write_message,
};

mod backend;
#[cfg(has_freerdp3)]
mod freerdp;

#[cfg(not(has_freerdp3))]
use backend::FreeRdpBackend;
use backend::{BackendError, ConnectParams, MockBackend, MockDropMode, TransportBackend};
#[cfg(has_freerdp3)]
use freerdp::FreeRdpBackend;

struct Options {
    backend: BackendKind,
    input_log: Option<PathBuf>,
    drop_mode: MockDropMode,
    companion_file: Option<PathBuf>,
    certificate_file: Option<PathBuf>,
}

#[derive(PartialEq, Eq)]
enum BackendKind {
    Mock,
    FreeRdp,
}

impl Options {
    fn parse() -> Result<Self, &'static str> {
        let mut args = env::args_os().skip(1);
        let mut backend = None;
        let mut input_log = None;
        let mut drop_mode = MockDropMode::None;
        let mut companion_file = None;
        let mut certificate_file = None;
        while let Some(arg) = args.next() {
            match arg.to_str() {
                Some("--backend") => backend = Some(args.next().ok_or("--backend needs a value")?),
                Some("--input-log") => {
                    input_log = Some(PathBuf::from(
                        args.next().ok_or("--input-log needs a path")?,
                    ));
                }
                Some("--companion-while-exists") => {
                    companion_file = Some(PathBuf::from(
                        args.next().ok_or("--companion-while-exists needs a path")?,
                    ));
                }
                Some("--certificate-file") => {
                    certificate_file = Some(PathBuf::from(
                        args.next().ok_or("--certificate-file needs a path")?,
                    ));
                }
                Some("--crash-on-input") => drop_mode = MockDropMode::CrashOnInput,
                Some("--disconnect-on-observe") => {
                    let kind = args
                        .next()
                        .and_then(|value| value.into_string().ok())
                        .ok_or("--disconnect-on-observe needs a reason")?;
                    let reason = match kind.as_str() {
                        "disconnected" => InterruptionReason::Disconnected,
                        "preempted" => InterruptionReason::Preempted,
                        "logged_off" => InterruptionReason::LoggedOff,
                        "auth_failed" => InterruptionReason::AuthFailed,
                        _ => {
                            return Err(
                                "--disconnect-on-observe must be disconnected, preempted, logged_off, or auth_failed",
                            );
                        }
                    };
                    drop_mode = MockDropMode::DisconnectOnObserve(reason);
                }
                _ => {
                    return Err(
                        "expected --backend <mock|freerdp>, --input-log <path>, --companion-while-exists <path>, --certificate-file <path>, --crash-on-input, or --disconnect-on-observe <reason>",
                    );
                }
            }
        }
        let backend = backend
            .or_else(|| env::var_os("RDP_USE_WORKER_BACKEND"))
            .unwrap_or_else(|| OsString::from("freerdp"));
        let backend = match backend.to_str() {
            Some("mock") => BackendKind::Mock,
            Some("freerdp") => BackendKind::FreeRdp,
            _ => return Err("backend must be mock or freerdp"),
        };
        if backend != BackendKind::Mock
            && (drop_mode != MockDropMode::None
                || input_log.is_some()
                || companion_file.is_some()
                || certificate_file.is_some())
        {
            return Err(
                "--crash-on-input, --disconnect-on-observe, --input-log, --companion-while-exists, and --certificate-file are only available with the mock backend",
            );
        }
        Ok(Self {
            backend,
            input_log,
            drop_mode,
            companion_file,
            certificate_file,
        })
    }
}

fn main() -> ExitCode {
    let options = match Options::parse() {
        Ok(options) => options,
        Err(message) => {
            eprintln!("rdp-worker: {message}");
            return ExitCode::FAILURE;
        }
    };
    let result = match options.backend {
        BackendKind::Mock => MockBackend::new(
            options.input_log.as_deref(),
            options.drop_mode,
            options.companion_file,
            options.certificate_file,
        )
        .and_then(|mut backend| serve(&mut backend)),
        BackendKind::FreeRdp => serve(&mut FreeRdpBackend::default()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("rdp-worker: {error}");
            ExitCode::FAILURE
        }
    }
}

struct Session {
    id: String,
    generation: u64,
}

struct Worker<'a> {
    backend: &'a mut dyn TransportBackend,
    session: Option<Session>,
}

fn serve(backend: &mut dyn TransportBackend) -> io::Result<()> {
    let mut worker = Worker {
        backend,
        session: None,
    };
    let result = worker.run(
        &mut io::stdin().lock(),
        &mut BufWriter::new(io::stdout().lock()),
    );
    if worker.session.is_some() {
        worker.backend.disconnect();
    }
    result
}

impl Worker<'_> {
    fn run(&mut self, input: &mut impl BufRead, output: &mut impl Write) -> io::Result<()> {
        respond(
            output,
            &WorkerResponse::Hello {
                handshake: WorkerHandshake {
                    version: IPC_VERSION,
                },
            },
        )?;
        loop {
            let request = match read_message(input, MAX_IPC_REQUEST_BYTES) {
                Ok(Some(request)) => request,
                Ok(None) => return Ok(()),
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof
                    ) =>
                {
                    // Parser diagnostics can include sensitive request text.
                    respond(
                        output,
                        &WorkerResponse::Error {
                            request_id: None,
                            session_id: None,
                            generation: None,
                            code: WorkerErrorCode::InvalidMessage,
                            message: "expected a bounded, newline-terminated worker request"
                                .to_owned(),
                            certificate_sha256: None,
                        },
                    )?;
                    return Err(io::Error::new(error.kind(), "invalid worker request"));
                }
                Err(error) => return Err(error),
            };

            let response = match request {
                WorkerRequest::Connect {
                    version,
                    request_id,
                    session_id,
                    generation,
                    ..
                } if version != IPC_VERSION => {
                    respond(
                        output,
                        &session_error(
                            request_id,
                            session_id,
                            generation,
                            BackendError::new(
                                WorkerErrorCode::IncompatibleVersion,
                                "worker IPC version does not match",
                            ),
                        ),
                    )?;
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "unsupported IPC version",
                    ));
                }
                WorkerRequest::Connect {
                    request_id,
                    session_id,
                    generation,
                    target,
                    prefs,
                    tls_fingerprint,
                    direct_auth,
                    avd_auth,
                    ..
                } => {
                    let result = if self.session.is_some() {
                        Err(BackendError::new(
                            WorkerErrorCode::AlreadyConnected,
                            "disconnect the active session before connecting another",
                        ))
                    } else {
                        let mut token_ipc_error: Option<io::Error> = None;
                        let result = self.backend.connect(
                            ConnectParams {
                                target: &target,
                                prefs: &prefs,
                                tls_fingerprint: tls_fingerprint.as_deref(),
                                direct_auth: direct_auth.as_ref(),
                                avd_auth: avd_auth.as_ref(),
                            },
                            &mut |scope, req_cnf| {
                                if let Some(error) = &token_ipc_error {
                                    return Err(error.to_string());
                                }
                                let response = WorkerResponse::TokenRequest {
                                    request_id,
                                    session_id: session_id.clone(),
                                    generation,
                                    scope: scope.to_owned(),
                                    req_cnf: req_cnf.to_owned(),
                                };
                                match respond(output, &response)
                                    .and_then(|()| read_token_response(input, request_id))
                                {
                                    Ok(result) => result,
                                    Err(error) => {
                                        let message = error.to_string();
                                        token_ipc_error = Some(error);
                                        Err(message)
                                    }
                                }
                            },
                        );
                        if let Some(error) = token_ipc_error {
                            if result.is_ok() {
                                self.backend.disconnect();
                            }
                            return Err(error);
                        }
                        result
                    };
                    match result {
                        Ok((width, height)) => {
                            self.session = Some(Session {
                                id: session_id.clone(),
                                generation,
                            });
                            WorkerResponse::Connected {
                                request_id,
                                session_id,
                                generation,
                                width,
                                height,
                            }
                        }
                        Err(error) => session_error(request_id, session_id, generation, error),
                    }
                }
                WorkerRequest::Observe {
                    request_id,
                    session_id,
                    generation,
                } => {
                    let result = match self.check_session(&session_id, generation) {
                        Ok(()) => self.backend.capture_rgba(),
                        Err(error) => Err(error),
                    };
                    match result {
                        Ok(frame) if frame.pixels.len() <= MAX_FRAME_BYTES => {
                            WorkerResponse::Frame {
                                request_id,
                                session_id,
                                generation,
                                width: frame.width,
                                height: frame.height,
                                rgba_base64: STANDARD.encode(&frame.pixels),
                            }
                        }
                        Ok(_) => session_error(
                            request_id,
                            session_id,
                            generation,
                            BackendError::new(
                                WorkerErrorCode::InvalidFrameGeometry,
                                "captured framebuffer exceeds the worker size limit",
                            ),
                        ),
                        Err(error) => session_error(request_id, session_id, generation, error),
                    }
                }
                WorkerRequest::SendInput {
                    request_id,
                    session_id,
                    generation,
                    actions,
                } => {
                    let result = self
                        .check_session(&session_id, generation)
                        .and_then(|()| self.backend.send_input(&actions));
                    match result {
                        Ok(queued_vs_handed_off) => WorkerResponse::InputAck {
                            request_id,
                            session_id,
                            generation,
                            queued_vs_handed_off,
                        },
                        Err(error) => session_error(request_id, session_id, generation, error),
                    }
                }
                WorkerRequest::DvcCall {
                    request_id,
                    session_id,
                    generation,
                    channel,
                    request,
                } => {
                    let result = self
                        .check_session(&session_id, generation)
                        .and_then(|()| self.backend.dvc_call(&channel, request));
                    match result {
                        Ok(response) => WorkerResponse::DvcReply {
                            request_id,
                            session_id,
                            generation,
                            response,
                        },
                        Err(error) => session_error(request_id, session_id, generation, error),
                    }
                }
                WorkerRequest::DvcStatus {
                    request_id,
                    session_id,
                    generation,
                    channel,
                } => {
                    let result = self
                        .check_session(&session_id, generation)
                        .and_then(|()| self.backend.dvc_open(&channel));
                    match result {
                        Ok(open) => WorkerResponse::DvcStatus {
                            request_id,
                            session_id,
                            generation,
                            open,
                        },
                        Err(error) => session_error(request_id, session_id, generation, error),
                    }
                }
                WorkerRequest::ClipboardRead {
                    request_id,
                    session_id,
                    generation,
                } => {
                    let result = self
                        .check_session(&session_id, generation)
                        .and_then(|()| self.backend.clipboard_read());
                    match result {
                        Ok((text, cached)) => WorkerResponse::ClipboardText {
                            request_id,
                            session_id,
                            generation,
                            text,
                            cached,
                        },
                        Err(error) => session_error(request_id, session_id, generation, error),
                    }
                }
                WorkerRequest::ClipboardWrite {
                    request_id,
                    session_id,
                    generation,
                    text,
                } => {
                    let result = self
                        .check_session(&session_id, generation)
                        .and_then(|()| self.backend.clipboard_write(&text));
                    match result {
                        Ok((announced, bytes)) => WorkerResponse::ClipboardAck {
                            request_id,
                            session_id,
                            generation,
                            announced,
                            bytes,
                        },
                        Err(error) => session_error(request_id, session_id, generation, error),
                    }
                }
                WorkerRequest::Disconnect {
                    request_id,
                    session_id,
                    generation,
                } => match self.check_session(&session_id, generation) {
                    Ok(()) => {
                        self.backend.disconnect();
                        self.session = None;
                        WorkerResponse::Interrupted {
                            request_id,
                            session_id,
                            generation,
                            reason: InterruptionReason::Disconnected,
                            detail: None,
                            error_info: None,
                        }
                    }
                    Err(error) => session_error(request_id, session_id, generation, error),
                },
                WorkerRequest::TokenResponse { request_id, .. } => WorkerResponse::Error {
                    request_id: Some(request_id),
                    session_id: None,
                    generation: None,
                    code: WorkerErrorCode::InvalidMessage,
                    message: "unexpected worker token response".to_owned(),
                    certificate_sha256: None,
                },
                WorkerRequest::Shutdown { .. } => return Ok(()),
            };
            respond(output, &response)?;
        }
    }

    fn check_session(&self, id: &str, generation: u64) -> Result<(), BackendError> {
        if self
            .session
            .as_ref()
            .is_some_and(|session| session.id == id && session.generation == generation)
        {
            Ok(())
        } else {
            Err(BackendError::STALE_SESSION)
        }
    }
}

fn read_token_response(
    input: &mut impl BufRead,
    request_id: u64,
) -> io::Result<Result<String, String>> {
    // Parser diagnostics can include sensitive response text.
    match read_message(input, MAX_IPC_REQUEST_BYTES)
        .map_err(|error| io::Error::new(error.kind(), "could not read worker token response"))?
    {
        Some(WorkerRequest::TokenResponse {
            request_id: response_id,
            token: Some(token),
            error: None,
        }) if response_id == request_id => Ok(Ok(token)),
        Some(WorkerRequest::TokenResponse {
            request_id: response_id,
            token: None,
            error: Some(error),
        }) if response_id == request_id => Ok(Err(error)),
        Some(_) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "expected a matching worker token response containing a token or an error",
        )),
        None => Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "worker token response stream closed",
        )),
    }
}

fn session_error(
    request_id: u64,
    session_id: String,
    generation: u64,
    error: BackendError,
) -> WorkerResponse {
    if let Some(info) = error.disconnect {
        return WorkerResponse::Interrupted {
            request_id,
            session_id,
            generation,
            reason: info.reason,
            detail: Some(info.detail),
            error_info: info.error_info,
        };
    }
    WorkerResponse::Error {
        request_id: Some(request_id),
        session_id: Some(session_id),
        generation: Some(generation),
        code: error.code,
        message: error.message.into_owned(),
        certificate_sha256: error.certificate_sha256,
    }
}

fn respond(output: &mut impl Write, response: &WorkerResponse) -> io::Result<()> {
    write_message(output, response, MAX_IPC_MESSAGE_BYTES)
}
