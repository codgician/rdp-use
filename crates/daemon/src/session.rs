use std::{
    collections::{BTreeMap, HashMap},
    fs::File,
    io::{self, BufReader},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, RwLock, Weak,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use rdp_use_protocol::{
    ActionResult, ActionStatus, BatchOutcome, CanonicalTarget, ClickPoint, ClipboardReadResponse,
    ClipboardWriteResponse, ConnectionPrefs, DesktopInputRequest, DesktopInputResponse,
    DesktopObserveRequest, DesktopObserveResponse, InputAction, InputPath, RecordingDetail, Rect,
    SessionState, SessionSummary, TargetProvider, TrajectoryCapture, TrajectoryEvent,
    TrajectoryMetadata, TrajectoryPayload,
    dvc::{DvcOp, DvcPayload},
    frame::FrameError,
    ipc::{
        AvdConnectAuth, DirectRdpAuth, Fingerprint, InputDelivery, InterruptionReason,
        MAX_IPC_REQUEST_BYTES, WorkerErrorCode,
    },
};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::broadcast;
use ts_rs::TS;
use uuid::Uuid;

use crate::{
    avd::{self, AvdError, RdpTokenVault},
    certificates::{CertificateStore, PendingCertificate, parse_sha256},
    devcenter::DevCenterVault,
    observe::{Frame, ObservationMode, Observations, valid_geometry},
    trajectory::{self, RecordingInfo, TrajectoryStore, read_events},
    worker::{ConnectAuth, DisconnectCause, Worker, WorkerConfig, WorkerError},
};

const MAX_SETTLE_MS: u64 = 1_000;
const PAINT_SAMPLE: Duration = Duration::from_millis(50);
const MAX_ACTIONS: usize = 128;
const MAX_ACTION_TEXT_BYTES: usize = 128 * 1024;
const MAX_BATCH_WAIT_MS: u64 = 5_000;
const MAX_CLIPBOARD_BYTES: usize = 512 * 1024;
/// Room for the clipboard write envelope around its JSON-escaped text.
const CLIPBOARD_IPC_TEXT_BUDGET: usize = MAX_IPC_REQUEST_BYTES - 1024;
const RECOVERY_BACKOFFS: &[Duration] = &[
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
];

/// Who is acting, decided by the token they connected with, never by request JSON.
// @compass agent-operator-by-default
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Caller {
    LocalOperator,
    Agent,
}

impl Caller {
    fn label(self) -> &'static str {
        match self {
            Self::LocalOperator => "local-operator",
            Self::Agent => "agent",
        }
    }
}

#[derive(Debug, Clone)]
pub struct DaemonConfig {
    pub worker: WorkerConfig,
    pub recording_dir: PathBuf,
    pub vault_path: Option<PathBuf>,
    pub rdp_credentials_file: Option<PathBuf>,
    /// Where the server certificates that a person confirmed are kept; `None` forgets
    /// them when the daemon stops.
    pub certificates_path: Option<PathBuf>,
    // @compass configurable-recording-detail
    pub recording: RecordingDetail,
    /// Automatically recover transient disconnects in the background with bounded backoff.
    pub auto_reconnect: bool,
    /// Override recovery backoff schedule (defaults to 1s, 2s, 5s).
    pub recovery_backoffs: Vec<Duration>,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            worker: WorkerConfig::default(),
            recording_dir: std::env::temp_dir().join("rdp-use-recordings"),
            vault_path: None,
            rdp_credentials_file: None,
            certificates_path: None,
            recording: RecordingDetail::default(),
            auto_reconnect: true,
            recovery_backoffs: RECOVERY_BACKOFFS.to_vec(),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DirectCredential {
    target_id: CanonicalTarget,
    user: String,
    password: String,
    domain: Option<String>,
    tls_fingerprint: Option<String>,
    #[serde(default)]
    secrets: BTreeMap<String, String>,
}

fn read_direct_credential(
    path: &Path,
    target_id: &CanonicalTarget,
    user: &str,
) -> Result<DirectCredential, DaemonError> {
    let file = File::open(path).map_err(|_| DaemonError::DirectCredentialsFile)?;
    let metadata = file
        .metadata()
        .map_err(|_| DaemonError::DirectCredentialsFile)?;
    if !metadata.is_file() {
        return Err(DaemonError::DirectCredentialsFile);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(DaemonError::DirectCredentialsFile);
        }
    }
    let entries: Vec<DirectCredential> = serde_json::from_reader(BufReader::new(file))
        .map_err(|_| DaemonError::DirectCredentialsFile)?;
    let mut matches = entries
        .into_iter()
        .filter(|entry| &entry.target_id == target_id && entry.user == user);
    let mut entry = matches
        .next()
        .ok_or(DaemonError::DirectCredentialsRequired)?;
    if matches.next().is_some()
        || entry.password.is_empty()
        || entry.secrets.values().any(String::is_empty)
    {
        return Err(DaemonError::DirectCredentialsFile);
    }
    if let Some(value) = &mut entry.tls_fingerprint {
        *value = parse_sha256(value).ok_or(DaemonError::DirectCredentialsFile)?;
    }
    Ok(entry)
}

/// Combines the fingerprint asked for with one that the operator or a person `vouched`
/// for. Without either, the host's own trust decides.
/// @compass person-confirms-server-certificate
fn expected_certificate(
    given: Option<Fingerprint>,
    vouched: Option<String>,
) -> Result<Option<Fingerprint>, DaemonError> {
    match (given, vouched) {
        (given, None) => Ok(given),
        (Some(given), Some(_)) if given.vouched => Ok(Some(given)),
        (Some(given), Some(sha256)) if given.sha256 != sha256 => Err(DaemonError::InvalidRequest(
            "tlsFingerprint differs from the certificate that the operator or a person confirmed for this server; leave it out to use the confirmed one",
        )),
        (_, Some(sha256)) => Ok(Some(Fingerprint {
            sha256,
            vouched: true,
        })),
    }
}

/// The actions as the worker gets them: with the text of each named secret.
fn with_secrets(
    actions: &[InputAction],
    path: Option<&Path>,
    target_id: &CanonicalTarget,
    user: &str,
) -> Result<Vec<InputAction>, DaemonError> {
    let secrets = match path {
        Some(path) => read_direct_credential(path, target_id, user)?.secrets,
        None => BTreeMap::new(),
    };
    actions
        .iter()
        .map(|action| match action {
            InputAction::TypeSecret { name } => match secrets.get(name) {
                Some(text) => Ok(InputAction::Type { text: text.clone() }),
                None => Err(DaemonError::SecretRequired {
                    configured: secrets.keys().cloned().collect(),
                }),
            },
            action => Ok(action.clone()),
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ConnectStage {
    RedeemingToken,
    ResolvingWorkspace,
    ConnectingRdp,
    FinalizingSession,
}

#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ConnectProgress {
    pub target_id: String,
    pub stage: ConnectStage,
    pub detail: String,
    #[ts(type = "number")]
    pub started_at_ms: u64,
}

#[derive(Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OpenSessionRequest {
    pub target_id: CanonicalTarget,
    pub user: String,
    #[ts(optional)]
    pub width: Option<u32>,
    #[ts(optional)]
    pub height: Option<u32>,
    #[ts(optional)]
    pub clipboard: Option<bool>,
    #[ts(optional)]
    pub reduced_effects: Option<bool>,
    #[ts(optional)]
    pub tls_fingerprint: Option<String>,
    #[ts(optional)]
    pub direct_auth: Option<DirectRdpAuth>,
    #[ts(optional)]
    pub avd_auth: Option<AvdConnectAuth>,
    #[serde(default)]
    pub force: bool,
}

impl OpenSessionRequest {
    pub fn new(target_id: CanonicalTarget, user: String) -> Self {
        Self {
            target_id,
            user,
            width: None,
            height: None,
            clipboard: None,
            reduced_effects: None,
            tls_fingerprint: None,
            direct_auth: None,
            avd_auth: None,
            force: false,
        }
    }

    fn prefs(&self, fallback: ConnectionPrefs) -> ConnectionPrefs {
        ConnectionPrefs {
            width: self.width.unwrap_or(fallback.width),
            height: self.height.unwrap_or(fallback.height),
            clipboard: self.clipboard.unwrap_or(fallback.clipboard),
            reduced_effects: self.reduced_effects.unwrap_or(fallback.reduced_effects),
        }
    }
}

#[derive(Debug, Error)]
pub enum DaemonError {
    #[error(
        "{active_user} already has an active session on {active_target_id} (generation {generation})"
    )]
    SessionConflict {
        active_user: String,
        active_target_id: CanonicalTarget,
        generation: u64,
    },
    #[error("requested startup preferences conflict with the active session")]
    PreferenceConflict,
    #[error("no active session for this target")]
    SessionNotFound,
    #[error("generation {requested} is stale; current generation is {current}")]
    StaleGeneration { requested: u64, current: u64 },
    #[error("session generation {generation} is interrupted ({reason}); reopen it to continue")]
    SessionInterrupted { generation: u64, reason: String },
    #[error("session generation {generation} is reconnecting ({reason})")]
    SessionReconnecting { generation: u64, reason: String },
    #[error("observation is unknown, belongs to a different caller, or has stale geometry")]
    StaleObservation,
    #[error("the authenticated caller is not authorized for this action")]
    Forbidden,
    #[error(
        "a person has taken over this session: its mouse, keyboard, clipboard, window focus, and closing are theirs until they release it; commands, files, and terminals keep working"
    )]
    HumanTakeover,
    #[error("no recording or frame has this ID")]
    RecordingNotFound,
    #[error("RDP clipboard redirection is disabled or unavailable for this session")]
    ClipboardDisabled,
    #[error("RDP clipboard request failed: {0}")]
    ClipboardFailed(String),
    #[error("{0}")]
    InvalidRequest(&'static str),
    #[error("{0}")]
    MalformedRequest(String),
    #[error("{0}")]
    Frame(#[from] FrameError),
    #[error("{0}")]
    WorkerUnavailable(String),
    #[error(transparent)]
    Avd(#[from] AvdError),
    #[error("trajectory storage failed: {0}")]
    Trajectory(#[from] io::Error),
    /// Only a person may be shown `certificate`, so the message leaves its fingerprint out.
    /// @compass person-confirms-server-certificate
    #[error(
        "{0} presented {1}. A person has to confirm it in the viewer or with `rdp-use trust {0}`; after that, open the session again",
        .certificate.target_id,
        if .certificate.confirmed_sha256.is_some() {
            "a different certificate from the one a person confirmed, so it may be another machine posing as this one"
        } else {
            "a certificate that nobody has confirmed yet"
        }
    )]
    CertificateUnconfirmed {
        certificate: Box<PendingCertificate>,
        caller: Caller,
    },
    #[error(
        "the server's certificate does not match the tlsFingerprint from the request or from the operator's credentials file"
    )]
    CertificateMismatch,
    #[error("ask the operator to configure Direct RDP credentials for this target and user")]
    DirectCredentialsRequired,
    #[error("the daemon's Direct RDP credentials file is unreadable, insecure, or invalid")]
    DirectCredentialsFile,
    #[error(
        "the operator has not configured a secret with this name for this target and user; configured names: {configured:?}"
    )]
    SecretRequired { configured: Vec<String> },
    #[error("could not read or save the confirmed server certificates: {0}")]
    Certificates(io::Error),
    #[error("daemon session registry is unavailable")]
    Internal,
}

type EventStream = broadcast::Sender<Arc<TrajectoryEvent>>;
type TargetHandle = Arc<Mutex<Target>>;

struct RecoveryCancel {
    cancelled: AtomicBool,
    lock: Mutex<()>,
    wake: Condvar,
}

impl RecoveryCancel {
    fn new() -> Self {
        Self {
            cancelled: AtomicBool::new(false),
            lock: Mutex::new(()),
            wake: Condvar::new(),
        }
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        let _guard = self.lock.lock();
        self.wake.notify_all();
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    fn sleep(&self, duration: Duration) -> bool {
        if self.is_cancelled() {
            return false;
        }
        let Ok(guard) = self.lock.lock() else {
            return false;
        };
        let result = self
            .wake
            .wait_timeout_while(guard, duration, |_| !self.is_cancelled());
        match result {
            Ok(_) => !self.is_cancelled(),
            Err(_) => false,
        }
    }
}

struct RecoveryTask {
    cancel: Arc<RecoveryCancel>,
    thread: Option<thread::JoinHandle<()>>,
}

impl RecoveryTask {
    fn cancel_and_drain(mut self) {
        self.cancel.cancel();
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

#[derive(Clone)]
struct ReconnectProfile {
    target_id: CanonicalTarget,
    user: String,
    prefs: ConnectionPrefs,
    /// From the request or the credentials file, not from a person's confirmation.
    tls_fingerprint: Option<Fingerprint>,
    direct_auth: Option<DirectRdpAuth>,
    avd_auth: Option<AvdConnectAuth>,
    discover_avd: bool,
}

impl ReconnectProfile {
    /// Whether this certificate is another one than the request or the credentials file names.
    fn rules_out(&self, sha256: &str) -> bool {
        self.tls_fingerprint
            .as_ref()
            .is_some_and(|expected| expected.sha256 != sha256)
    }
}

struct RecoveryRuntime {
    worker: WorkerConfig,
    recording_dir: PathBuf,
    recording: RecordingDetail,
    auto_reconnect: bool,
    recovery_backoffs: Vec<Duration>,
    vault: Arc<RdpTokenVault>,
    certificates: Arc<CertificateStore>,
}

pub struct DaemonCore {
    config: DaemonConfig,
    vault: Arc<RdpTokenVault>,
    certificates: Arc<CertificateStore>,
    devcenter: DevCenterVault,
    targets: RwLock<HashMap<CanonicalTarget, TargetHandle>>,
    connect_progress: Mutex<HashMap<String, ConnectProgress>>,
}

struct ConnectProgressGuard<'a> {
    core: &'a DaemonCore,
    target_key: String,
    started_at_ms: u64,
}

impl<'a> ConnectProgressGuard<'a> {
    fn new(
        core: &'a DaemonCore,
        target_id: &CanonicalTarget,
        stage: ConnectStage,
        detail: &str,
    ) -> Self {
        let started_at_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
        let guard = Self {
            core,
            target_key: target_id.as_str().to_owned(),
            started_at_ms,
        };
        guard.set(stage, detail);
        guard
    }

    fn set(&self, stage: ConnectStage, detail: &str) {
        if let Ok(mut map) = self.core.connect_progress.lock() {
            map.insert(
                self.target_key.clone(),
                ConnectProgress {
                    target_id: self.target_key.clone(),
                    stage,
                    detail: detail.to_owned(),
                    started_at_ms: self.started_at_ms,
                },
            );
        }
    }
}

impl Drop for ConnectProgressGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut map) = self.core.connect_progress.lock() {
            map.remove(&self.target_key);
        }
    }
}

struct Target {
    generation: u64,
    session: Option<Session>,
    recovery: Option<RecoveryTask>,
    archives: Vec<PathBuf>,
    events: EventStream,
}

impl Target {
    fn new() -> Self {
        Self {
            generation: 0,
            session: None,
            recovery: None,
            archives: Vec::new(),
            events: broadcast::channel(128).0,
        }
    }

    fn take_recovery(&mut self) -> Option<RecoveryTask> {
        if let Some(task) = self.recovery.as_ref() {
            task.cancel.cancel();
        }
        self.recovery.take()
    }

    fn active(&mut self) -> Result<&mut Session, DaemonError> {
        self.session.as_mut().ok_or(DaemonError::SessionNotFound)
    }

    fn check_generation(&self, requested: u64) -> Result<(), DaemonError> {
        if requested != self.generation {
            return Err(DaemonError::StaleGeneration {
                requested,
                current: self.generation,
            });
        }
        Ok(())
    }

    fn close_locked(&mut self, caller: Caller) -> Result<(), DaemonError> {
        let session = self.active()?;
        session.check_control("connection_close", caller)?;
        let audit = Audit::new("connection_close", caller.label());
        if let Some(worker) = session.worker.take() {
            worker.close();
        }
        let result = session.record(
            &audit,
            "closed",
            "session closed",
            Detail::None,
            TrajectoryCapture::None,
        );
        let archive = session.trajectory.path();
        self.session = None;
        self.archives.push(archive);
        result
    }
}

impl Drop for DaemonCore {
    fn drop(&mut self) {
        let handles: Vec<_> = self
            .targets
            .read()
            .map(|map| map.values().cloned().collect())
            .unwrap_or_default();
        for handle in handles {
            let _ = Self::cancel_and_drain_recovery(&handle);
        }
    }
}

impl DaemonCore {
    pub fn new(mut config: DaemonConfig) -> Self {
        let devcenter_vault_path = config
            .vault_path
            .as_ref()
            .map(|path| path.with_file_name("devcenter-vault.json"));
        Self {
            vault: Arc::new(RdpTokenVault::new(config.vault_path.take())),
            certificates: Arc::new(CertificateStore::new(config.certificates_path.take())),
            devcenter: DevCenterVault::new(devcenter_vault_path),
            config,
            targets: RwLock::new(HashMap::new()),
            connect_progress: Mutex::new(HashMap::new()),
        }
    }

    fn recovery_runtime(&self) -> Arc<RecoveryRuntime> {
        Arc::new(RecoveryRuntime {
            worker: self.config.worker.clone(),
            recording_dir: self.config.recording_dir.clone(),
            recording: self.config.recording,
            auto_reconnect: self.config.auto_reconnect,
            recovery_backoffs: self.config.recovery_backoffs.clone(),
            vault: Arc::clone(&self.vault),
            certificates: Arc::clone(&self.certificates),
        })
    }

    fn refresh_target(&self, handle: &TargetHandle, target: &mut Target) {
        let ended = target
            .session
            .as_ref()
            .and_then(|session| session.worker.as_ref())
            .is_some_and(Worker::ended);
        if ended {
            let cause = DisconnectCause {
                reason: InterruptionReason::Disconnected,
                detail: "worker process exited unexpectedly".to_owned(),
            };
            self.handle_disconnect(handle, target, cause);
        }
    }

    fn handle_disconnect(
        &self,
        handle: &TargetHandle,
        target: &mut Target,
        cause: DisconnectCause,
    ) {
        handle_disconnect_with_runtime(handle, target, cause, &self.recovery_runtime());
    }

    fn cancel_and_drain_recovery(handle: &TargetHandle) -> Result<(), DaemonError> {
        let task = {
            let mut target = lock(handle)?;
            target.take_recovery()
        };
        if let Some(task) = task {
            task.cancel_and_drain();
        }
        Ok(())
    }

    pub fn connect_progress(&self) -> Vec<ConnectProgress> {
        self.connect_progress
            .lock()
            .map(|map| map.values().cloned().collect())
            .unwrap_or_default()
    }

    pub(crate) fn vault(&self) -> &RdpTokenVault {
        &self.vault
    }

    pub fn devcenter(&self) -> &DevCenterVault {
        &self.devcenter
    }

    pub fn bootstrap_drive_dir(&self) -> Option<&std::path::Path> {
        self.config.worker.bootstrap_drive_dir.as_deref()
    }

    fn target(&self, target_id: &CanonicalTarget) -> Result<TargetHandle, DaemonError> {
        self.targets
            .read()
            .map_err(|_| DaemonError::Internal)?
            .get(target_id)
            .cloned()
            .ok_or(DaemonError::SessionNotFound)
    }

    pub fn pending_certificates(&self) -> Result<Vec<PendingCertificate>, DaemonError> {
        self.certificates
            .pending()
            .map_err(DaemonError::Certificates)
    }

    pub fn confirm_certificate(
        &self,
        target: &CanonicalTarget,
        sha256: &str,
    ) -> Result<(), DaemonError> {
        if self
            .certificates
            .confirm(target, sha256)
            .map_err(DaemonError::Certificates)?
        {
            Ok(())
        } else {
            Err(DaemonError::InvalidRequest(
                "this certificate is not waiting for confirmation; try to connect again and check the new fingerprint",
            ))
        }
    }

    pub fn open_session(&self, request: OpenSessionRequest) -> Result<SessionSummary, DaemonError> {
        self.open_session_as(request, Caller::LocalOperator)
    }

    pub fn open_session_as(
        &self,
        mut request: OpenSessionRequest,
        caller: Caller,
    ) -> Result<SessionSummary, DaemonError> {
        if caller == Caller::Agent && (request.direct_auth.is_some() || request.avd_auth.is_some())
        {
            return Err(DaemonError::Forbidden);
        }
        if request.user.trim().is_empty() || request.user.len() > 256 {
            return Err(DaemonError::InvalidRequest("user must contain 1–256 bytes"));
        }
        let handle = Arc::clone(
            self.targets
                .write()
                .map_err(|_| DaemonError::Internal)?
                .entry(request.target_id.clone())
                .or_insert_with(|| Arc::new(Mutex::new(Target::new()))),
        );
        let mut prefs = request.prefs(ConnectionPrefs::default());
        let mut tls_fingerprint = match request.tls_fingerprint.take() {
            Some(value) => Some(Fingerprint {
                sha256: parse_sha256(&value).ok_or(DaemonError::InvalidRequest(
                    "tlsFingerprint must be a SHA-256 fingerprint of 64 hex digits",
                ))?,
                vouched: caller == Caller::LocalOperator,
            }),
            None => None,
        };
        let (pending_recovery, named, certificate, direct_auth) = {
            let mut inherited = None;
            let mut target = lock(&handle)?;
            self.refresh_target(&handle, &mut target);
            if let Some(active) = &mut target.session {
                if active.summary.user == request.user {
                    prefs = request.prefs(active.prefs);
                    let earlier = active.tls_fingerprint.as_ref();
                    if prefs != active.prefs
                        || tls_fingerprint
                            .as_ref()
                            .is_some_and(|given| earlier.is_none_or(|e| e.sha256 != given.sha256))
                    {
                        return Err(DaemonError::PreferenceConflict);
                    }
                    inherited = earlier.cloned();
                    if active.worker.is_some() && !request.force {
                        return Ok(active.summary.clone());
                    }
                } else if !request.force {
                    return Err(DaemonError::SessionConflict {
                        active_user: active.summary.user.clone(),
                        active_target_id: active.summary.target_id.clone(),
                        generation: active.summary.generation,
                    });
                }
                // Before recovery is cancelled, so a refusal leaves it running.
                active.check_control("connection_close", caller)?;
            }
            if !valid_geometry(prefs.width, prefs.height) {
                return Err(DaemonError::InvalidRequest("invalid desktop dimensions"));
            }
            let mut configured = None;
            let direct_auth = match request.direct_auth.take() {
                None if request.target_id.provider() == TargetProvider::DirectRdp => {
                    let path = self
                        .config
                        .rdp_credentials_file
                        .as_deref()
                        .ok_or(DaemonError::DirectCredentialsRequired)?;
                    let entry = read_direct_credential(path, &request.target_id, &request.user)?;
                    configured = entry.tls_fingerprint;
                    Some(DirectRdpAuth {
                        username: entry.user,
                        password: entry.password,
                        domain: entry.domain,
                    })
                }
                auth => auth,
            };
            // The operator may have changed the file since the earlier session was opened.
            if configured.is_none() && !tls_fingerprint.as_ref().is_some_and(|given| given.vouched)
            {
                tls_fingerprint = inherited.or(tls_fingerprint);
            }
            let named = expected_certificate(tls_fingerprint.clone(), configured)?;
            let confirmed = self
                .certificates
                .confirmed(&request.target_id)
                .map_err(DaemonError::Certificates)?;
            let certificate = expected_certificate(named.clone(), confirmed)?;
            (target.take_recovery(), named, certificate, direct_auth)
        };
        if let Some(task) = pending_recovery {
            task.cancel_and_drain();
        }
        let mut target = lock(&handle)?;
        if target.session.is_some() {
            target.close_locked(caller)?;
        }
        let is_avd = request.target_id.provider() == TargetProvider::AvdDevbox;
        let discover_avd = is_avd && request.avd_auth.is_none();
        let progress = ConnectProgressGuard::new(
            self,
            &request.target_id,
            if discover_avd {
                ConnectStage::RedeemingToken
            } else {
                ConnectStage::ConnectingRdp
            },
            if discover_avd {
                "Redeeming AVD gateway token from Entra…"
            } else {
                "Connecting to remote desktop…"
            },
        );
        let mut avd_auth = if discover_avd {
            let (_, box_name) = request
                .target_id
                .as_str()
                .rsplit_once('/')
                .expect("AVD targets have a provider prefix and identifier");
            Some(avd::block_on(async {
                let gateway_bearer = self.vault.redeem_gateway_bearer().await?;
                progress.set(
                    ConnectStage::ResolvingWorkspace,
                    "Resolving AVD workspace feed and .rdpw launch file…",
                );
                avd::resolve_avd_rdpw(&gateway_bearer, box_name).await
            })?)
        } else {
            request.avd_auth
        };
        if let Some(auth) = avd_auth.as_mut()
            && auth.username.is_none()
        {
            auth.username = Some(request.user.clone());
        }
        let token_vault = is_avd.then_some(self.vault.as_ref());
        let reconnect_profile = ReconnectProfile {
            target_id: request.target_id.clone(),
            user: request.user.clone(),
            prefs,
            tls_fingerprint: named,
            direct_auth: direct_auth.clone(),
            avd_auth: (!discover_avd).then(|| avd_auth.clone()).flatten(),
            discover_avd,
        };
        target.generation += 1;
        let generation = target.generation;
        let audit = Audit::new("connection_open", caller.label());
        let on_end = make_on_end(Arc::downgrade(&handle), generation, self.recovery_runtime());
        progress.set(
            ConnectStage::ConnectingRdp,
            if is_avd {
                "Connecting through AVD gateway and negotiating RDS AAD…"
            } else {
                "Negotiating TLS and RDP session…"
            },
        );
        let (worker, width, height) = Worker::connect(
            &self.config.worker,
            request.target_id.clone(),
            generation,
            prefs,
            ConnectAuth {
                tls_fingerprint: certificate,
                direct_auth,
                avd_auth,
            },
            token_vault,
            on_end,
        )
        .map_err(|error| match error {
            WorkerError::Token(error) => DaemonError::Avd(error),
            WorkerError::UntrustedCertificate(sha256) if reconnect_profile.rules_out(&sha256) => {
                DaemonError::CertificateMismatch
            }
            WorkerError::UntrustedCertificate(sha256) => {
                match self.certificates.hold(&request.target_id, sha256) {
                    Ok(certificate) => DaemonError::CertificateUnconfirmed {
                        certificate: Box::new(certificate),
                        caller,
                    },
                    Err(error) => DaemonError::Certificates(error),
                }
            }
            error => DaemonError::WorkerUnavailable(error.to_string()),
        })?;
        if !valid_geometry(width, height) {
            return Err(DaemonError::WorkerUnavailable(
                WorkerError::Protocol.to_string(),
            ));
        }
        progress.set(
            ConnectStage::FinalizingSession,
            "Session authenticated — initializing trajectory and first frame…",
        );
        let trajectory = TrajectoryStore::create(
            &self.config.recording_dir,
            &request.target_id,
            &request.user,
            generation,
            self.config.recording,
            target.events.clone(),
        )?;
        let summary = SessionSummary {
            provider: request.target_id.provider(),
            target_id: request.target_id,
            user: request.user,
            state: SessionState::Connected,
            generation,
            width,
            height,
            auth_status: "connected".to_owned(),
            companion_status: "unavailable".to_owned(),
            human_takeover: false,
            recording: self.config.recording,
            disconnect_reason: None,
        };
        let mut session = Session {
            summary,
            prefs,
            tls_fingerprint,
            reconnect: reconnect_profile,
            worker: Some(worker),
            observations: Observations::default(),
            trajectory,
        };
        session.probe_companion_status_if_connected();
        session.record(
            &audit,
            "connected",
            "session connected",
            Detail::None,
            TrajectoryCapture::None,
        )?;
        let summary = session.summary.clone();
        target.session = Some(session);
        Ok(summary)
    }

    pub fn sessions(&self) -> Result<Vec<SessionSummary>, DaemonError> {
        let handles: Vec<_> = self
            .targets
            .read()
            .map_err(|_| DaemonError::Internal)?
            .values()
            .cloned()
            .collect();
        let mut sessions = Vec::with_capacity(handles.len());
        for handle in handles {
            let mut target = lock(&handle)?;
            self.refresh_target(&handle, &mut target);
            if let Ok(session) = target.active() {
                session.probe_companion_status_if_connected();
                sessions.push(session.summary.clone());
            }
        }
        sessions
            .sort_unstable_by(|left, right| left.target_id.as_str().cmp(right.target_id.as_str()));
        Ok(sessions)
    }

    pub fn session(&self, target: &CanonicalTarget) -> Result<SessionSummary, DaemonError> {
        let handle = self.target(target)?;
        let mut target = lock(&handle)?;
        self.refresh_target(&handle, &mut target);
        let session = target.active()?;
        session.probe_companion_status_if_connected();
        Ok(session.summary.clone())
    }

    pub fn close_session(
        &self,
        target: &CanonicalTarget,
        caller: Caller,
    ) -> Result<(), DaemonError> {
        let handle = self.target(target)?;
        if let Some(session) = &mut lock(&handle)?.session {
            session.check_control("connection_close", caller)?;
        }
        Self::cancel_and_drain_recovery(&handle)?;
        lock(&handle)?.close_locked(caller)
    }

    pub fn observe(
        &self,
        target: &CanonicalTarget,
        generation: u64,
        caller: Caller,
        request: DesktopObserveRequest,
    ) -> Result<DesktopObserveResponse, DaemonError> {
        self.observe_inner(
            target,
            Some(generation),
            caller,
            request,
            ObservationMode::Api,
        )
    }

    pub(crate) fn observe_current(
        &self,
        target: &CanonicalTarget,
        generation: Option<u64>,
        caller: Caller,
        request: DesktopObserveRequest,
    ) -> Result<DesktopObserveResponse, DaemonError> {
        self.observe_inner(target, generation, caller, request, ObservationMode::Api)
    }

    pub(crate) fn stream_frame(
        &self,
        target: &CanonicalTarget,
        caller: Caller,
        since: Option<String>,
    ) -> Result<DesktopObserveResponse, DaemonError> {
        let request = DesktopObserveRequest {
            since,
            ..Default::default()
        };
        self.observe_inner(target, None, caller, request, ObservationMode::Stream)
    }

    fn observe_inner(
        &self,
        target: &CanonicalTarget,
        generation: Option<u64>,
        caller: Caller,
        request: DesktopObserveRequest,
        mode: ObservationMode,
    ) -> Result<DesktopObserveResponse, DaemonError> {
        let handle = self.target(target)?;
        let mut target = lock(&handle)?;
        self.refresh_target(&handle, &mut target);
        if let Some(generation) = generation {
            target.check_generation(generation)?;
        }
        let runtime = self.recovery_runtime();
        let (result, disconnected) = {
            let session = target.active()?;
            session.observe(caller, request, mode)
        };
        if let Some(cause) = disconnected {
            handle_disconnect_with_runtime(&handle, &mut target, cause, &runtime);
            return Err(target.active()?.unavailable_error());
        }
        result
    }

    pub fn send_input(
        &self,
        target: &CanonicalTarget,
        caller: Caller,
        request: DesktopInputRequest,
    ) -> Result<DesktopInputResponse, DaemonError> {
        let handle = self.target(target)?;
        let mut target = lock(&handle)?;
        self.refresh_target(&handle, &mut target);
        target.check_generation(request.generation)?;
        let runtime = self.recovery_runtime();
        let (result, disconnected) = {
            let session = target.active()?;
            session.send_input(caller, request, self.config.rdp_credentials_file.as_deref())
        };
        if let Some(cause) = disconnected {
            handle_disconnect_with_runtime(&handle, &mut target, cause, &runtime);
            if matches!(result, Err(DaemonError::SessionInterrupted { .. })) {
                return Err(target.active()?.unavailable_error());
            }
        }
        result
    }

    pub fn dvc_call(
        &self,
        target: &CanonicalTarget,
        caller: Caller,
        op: rdp_use_protocol::dvc::DvcOp,
        request_id: Option<String>,
    ) -> Result<rdp_use_protocol::dvc::DvcResponse, DaemonError> {
        // explicit-authority: a Human terminal grant derives from the trusted caller
        // identity, never from a client-supplied holder label.
        if caller != Caller::LocalOperator
            && matches!(
                op,
                rdp_use_protocol::dvc::DvcOp::TerminalControl {
                    holder: rdp_use_protocol::dvc::TerminalHolder::Human,
                    ..
                }
            )
        {
            return Err(DaemonError::Forbidden);
        }
        let handle = self.target(target)?;
        let mut target = lock(&handle)?;
        self.refresh_target(&handle, &mut target);
        let runtime = self.recovery_runtime();
        let (result, disconnected) = {
            let session = target.active()?;
            session.dvc_call(caller, op, request_id)
        };
        if let Some(cause) = disconnected {
            handle_disconnect_with_runtime(&handle, &mut target, cause, &runtime);
            return Err(target.active()?.unavailable_error());
        }
        result
    }

    pub fn clipboard_read(
        &self,
        target: &CanonicalTarget,
        caller: Caller,
    ) -> Result<ClipboardReadResponse, DaemonError> {
        let handle = self.target(target)?;
        let mut target = lock(&handle)?;
        self.refresh_target(&handle, &mut target);
        let runtime = self.recovery_runtime();
        let (result, disconnected) = target.active()?.clipboard_read(caller);
        if let Some(cause) = disconnected {
            handle_disconnect_with_runtime(&handle, &mut target, cause, &runtime);
            return Err(target.active()?.unavailable_error());
        }
        result
    }

    pub fn clipboard_write(
        &self,
        target: &CanonicalTarget,
        caller: Caller,
        text: String,
    ) -> Result<ClipboardWriteResponse, DaemonError> {
        let handle = self.target(target)?;
        let mut target = lock(&handle)?;
        self.refresh_target(&handle, &mut target);
        let runtime = self.recovery_runtime();
        let (result, disconnected) = target.active()?.clipboard_write(caller, text);
        if let Some(cause) = disconnected {
            handle_disconnect_with_runtime(&handle, &mut target, cause, &runtime);
            return Err(target.active()?.unavailable_error());
        }
        result
    }

    pub fn set_takeover(
        &self,
        target: &CanonicalTarget,
        caller: Caller,
        active: bool,
    ) -> Result<SessionSummary, DaemonError> {
        if caller != Caller::LocalOperator {
            return Err(DaemonError::Forbidden);
        }
        let handle = self.target(target)?;
        let mut target = lock(&handle)?;
        let session = target.active()?;
        let audit = Audit::new("human_takeover", caller.label());
        let outcome = if active { "active" } else { "released" };
        session.record(
            &audit,
            outcome,
            "operator control",
            Detail::None,
            TrajectoryCapture::None,
        )?;
        session.summary.human_takeover = active;
        Ok(session.summary.clone())
    }

    pub fn events(&self, target: &CanonicalTarget) -> Result<Vec<TrajectoryEvent>, DaemonError> {
        let handle = self.target(target)?;
        let mut target = lock(&handle)?;
        let mut events = Vec::new();
        for path in &target.archives {
            events.extend(read_events(path)?);
        }
        if let Ok(session) = target.active() {
            events.extend(session.trajectory.events()?);
        }
        Ok(events)
    }

    pub fn trajectory_path(&self, target: &CanonicalTarget) -> Result<PathBuf, DaemonError> {
        Ok(lock(&self.target(target)?)?.active()?.trajectory.path())
    }

    /// Every recording on this machine, including those from earlier daemon runs.
    pub fn recordings(&self) -> Result<Vec<RecordingInfo>, DaemonError> {
        Ok(trajectory::list(&self.config.recording_dir)?)
    }

    pub fn recording(&self, id: &str) -> Result<RecordingInfo, DaemonError> {
        trajectory::info(&self.config.recording_dir, id)?.ok_or(DaemonError::RecordingNotFound)
    }

    pub fn recording_events(&self, id: &str) -> Result<Vec<TrajectoryEvent>, DaemonError> {
        let info = self.recording(id)?;
        Ok(trajectory::recording_events(
            &self.config.recording_dir,
            &info.recording_id,
        )?)
    }

    /// The PNG behind the `frameRef` `<id>/<frame>`.
    pub fn recording_frame(&self, id: &str, frame: &str) -> Result<Vec<u8>, DaemonError> {
        trajectory::frame(&self.config.recording_dir, id, frame)?
            .ok_or(DaemonError::RecordingNotFound)
    }

    pub fn subscribe(
        &self,
        target: &CanonicalTarget,
    ) -> Result<broadcast::Receiver<Arc<TrajectoryEvent>>, DaemonError> {
        let handle = self.target(target)?;
        let mut target = lock(&handle)?;
        target.active()?;
        Ok(target.events.subscribe())
    }
}

fn lock(target: &TargetHandle) -> Result<MutexGuard<'_, Target>, DaemonError> {
    target.lock().map_err(|_| DaemonError::Internal)
}

fn make_on_end(
    watched: Weak<Mutex<Target>>,
    generation: u64,
    runtime: Arc<RecoveryRuntime>,
) -> impl FnOnce() + Send + 'static {
    move || {
        let Some(handle) = watched.upgrade() else {
            return;
        };
        let Ok(mut target) = handle.lock() else {
            return;
        };
        if target.generation != generation {
            return;
        }
        let ended = target
            .session
            .as_ref()
            .and_then(|session| session.worker.as_ref())
            .is_some_and(Worker::ended);
        if ended {
            let cause = DisconnectCause {
                reason: InterruptionReason::Disconnected,
                detail: "worker process exited unexpectedly".to_owned(),
            };
            handle_disconnect_with_runtime(&handle, &mut target, cause, &runtime);
        }
    }
}

fn handle_disconnect_with_runtime(
    handle: &TargetHandle,
    target: &mut Target,
    cause: DisconnectCause,
    runtime: &Arc<RecoveryRuntime>,
) {
    let Some(session) = target.session.as_mut() else {
        return;
    };
    if session.worker.take().is_none() {
        return;
    }
    session.observations.clear();
    session.summary.disconnect_reason = Some(cause.detail.clone());

    let should_recover =
        runtime.auto_reconnect && cause.is_retryable() && !runtime.recovery_backoffs.is_empty();

    if !should_recover {
        session.summary.state = SessionState::Interrupted;
        session.summary.auth_status = "interrupted".to_owned();
        let audit = Audit::new("connection_state", "worker");
        if let Err(error) = session.record(
            &audit,
            "interrupted",
            &cause.detail,
            Detail::None,
            TrajectoryCapture::None,
        ) {
            eprintln!("rdp-use-daemon: {error}");
        }
        return;
    }

    session.summary.state = SessionState::Reconnecting;
    session.summary.auth_status = "reconnecting".to_owned();
    let audit = Audit::new("connection_state", "recovery");
    let detail = format!("reconnecting after disconnect: {}", cause.detail);
    if let Err(error) = session.record(
        &audit,
        "reconnecting",
        &detail,
        Detail::None,
        TrajectoryCapture::None,
    ) {
        eprintln!("rdp-use-daemon: {error}");
    }

    let profile = session.reconnect.clone();
    let interrupted_generation = session.summary.generation;
    let cancel = Arc::new(RecoveryCancel::new());
    let cancel_worker = Arc::clone(&cancel);
    let target_handle = Arc::clone(handle);
    let runtime = Arc::clone(runtime);

    let thread = thread::Builder::new()
        .name(format!("rdp-recover-{}", profile.target_id.as_str()))
        .spawn(move || {
            run_recovery_loop(
                target_handle,
                interrupted_generation,
                profile,
                cause.detail,
                cancel_worker,
                runtime,
            );
        })
        .ok();

    if let Some(thread) = thread {
        target.recovery = Some(RecoveryTask {
            cancel,
            thread: Some(thread),
        });
    } else {
        session.summary.state = SessionState::Interrupted;
        session.summary.auth_status = "interrupted".to_owned();
    }
}

fn is_non_retryable_avd_error(error: &AvdError) -> bool {
    matches!(
        error,
        AvdError::MissingRefreshToken
            | AvdError::RefreshRejected(_)
            | AvdError::AccountChanged
            | AvdError::InvalidImport
            | AvdError::BoxNotFound
    )
}

fn is_non_retryable_worker_error(error: &WorkerError) -> bool {
    match error {
        WorkerError::Token(avd) => is_non_retryable_avd_error(avd),
        WorkerError::UntrustedCertificate(_) => true,
        WorkerError::Rejected(code, _) => matches!(
            code,
            WorkerErrorCode::InvalidTarget
                | WorkerErrorCode::IncompatibleVersion
                | WorkerErrorCode::InvalidFrameGeometry
        ),
        _ => false,
    }
}

fn run_recovery_loop(
    handle: TargetHandle,
    interrupted_generation: u64,
    profile: ReconnectProfile,
    initial_reason: String,
    cancel: Arc<RecoveryCancel>,
    runtime: Arc<RecoveryRuntime>,
) {
    let mut last_error = initial_reason;
    let total_attempts = runtime.recovery_backoffs.len();

    for (index, &backoff) in runtime.recovery_backoffs.iter().enumerate() {
        if !cancel.sleep(backoff) {
            return;
        }
        let attempt = index + 1;
        let next_generation = {
            let Ok(target) = handle.lock() else {
                return;
            };
            if target.generation != interrupted_generation
                || target.session.as_ref().is_none_or(|s| {
                    s.summary.state != SessionState::Reconnecting
                        || s.summary.generation != interrupted_generation
                })
            {
                return;
            }
            interrupted_generation + 1
        };

        let is_avd = profile.target_id.provider() == TargetProvider::AvdDevbox;
        let mut avd_auth = if profile.discover_avd {
            let Some((_, box_name)) = profile.target_id.as_str().rsplit_once('/') else {
                last_error = "invalid AVD target ID".to_owned();
                break;
            };
            match avd::block_on(async {
                let gateway_bearer = runtime.vault.redeem_gateway_bearer().await?;
                avd::resolve_avd_rdpw(&gateway_bearer, box_name).await
            }) {
                Ok(auth) => Some(auth),
                Err(error) => {
                    let stop = is_non_retryable_avd_error(&error);
                    last_error = error.to_string();
                    if stop {
                        break;
                    }
                    continue;
                }
            }
        } else {
            profile.avd_auth.clone()
        };
        if let Some(auth) = avd_auth.as_mut()
            && auth.username.is_none()
        {
            auth.username = Some(profile.user.clone());
        }

        if cancel.is_cancelled() {
            return;
        }

        let certificate = match runtime
            .certificates
            .confirmed(&profile.target_id)
            .map_err(DaemonError::Certificates)
            .and_then(|confirmed| expected_certificate(profile.tls_fingerprint.clone(), confirmed))
        {
            Ok(certificate) => certificate,
            Err(error) => {
                last_error = error.to_string();
                break;
            }
        };
        let token_vault = is_avd.then_some(runtime.vault.as_ref());
        let on_end = make_on_end(
            Arc::downgrade(&handle),
            next_generation,
            Arc::clone(&runtime),
        );
        let connected = Worker::connect(
            &runtime.worker,
            profile.target_id.clone(),
            next_generation,
            profile.prefs,
            ConnectAuth {
                tls_fingerprint: certificate,
                direct_auth: profile.direct_auth.clone(),
                avd_auth,
            },
            token_vault,
            on_end,
        );

        match connected {
            Ok((worker, width, height)) if valid_geometry(width, height) => {
                let Ok(mut target) = handle.lock() else {
                    worker.close();
                    return;
                };
                if cancel.is_cancelled()
                    || target.generation != interrupted_generation
                    || target.session.as_ref().is_none_or(|s| {
                        s.summary.state != SessionState::Reconnecting
                            || s.summary.generation != interrupted_generation
                    })
                {
                    worker.close();
                    return;
                }
                let trajectory = match TrajectoryStore::create(
                    &runtime.recording_dir,
                    &profile.target_id,
                    &profile.user,
                    next_generation,
                    runtime.recording,
                    target.events.clone(),
                ) {
                    Ok(store) => store,
                    Err(error) => {
                        worker.close();
                        last_error = format!("trajectory storage failed: {error}");
                        break;
                    }
                };
                let preserve_takeover = target
                    .session
                    .as_ref()
                    .is_some_and(|s| s.summary.human_takeover);
                let mut tls_fingerprint = None;
                if let Some(old) = target.session.take() {
                    tls_fingerprint = old.tls_fingerprint;
                    target.archives.push(old.trajectory.path());
                }
                target.generation = next_generation;
                let summary = SessionSummary {
                    provider: profile.target_id.provider(),
                    target_id: profile.target_id.clone(),
                    user: profile.user.clone(),
                    state: SessionState::Connected,
                    generation: next_generation,
                    width,
                    height,
                    auth_status: "connected".to_owned(),
                    companion_status: "unavailable".to_owned(),
                    human_takeover: preserve_takeover,
                    recording: runtime.recording,
                    disconnect_reason: None,
                };
                let audit = Audit::new("connection_open", "recovery");
                let note = format!(
                    "reconnected on attempt {attempt}/{total_attempts} (generation {next_generation})"
                );
                let mut session = Session {
                    summary,
                    prefs: profile.prefs,
                    tls_fingerprint,
                    reconnect: profile,
                    worker: Some(worker),
                    observations: Observations::default(),
                    trajectory,
                };
                session.probe_companion_status_if_connected();
                if let Err(error) = session.record(
                    &audit,
                    "reconnected",
                    &note,
                    Detail::None,
                    TrajectoryCapture::None,
                ) {
                    eprintln!("rdp-use-daemon: {error}");
                }
                target.session = Some(session);
                target.recovery = None;
                return;
            }
            Ok((worker, _, _)) => {
                worker.close();
                last_error = WorkerError::Protocol.to_string();
                break;
            }
            Err(error) => {
                let stop = is_non_retryable_worker_error(&error);
                last_error = error.to_string();
                if let WorkerError::UntrustedCertificate(sha256) = error
                    && !profile.rules_out(&sha256)
                    && let Err(error) = runtime.certificates.hold(&profile.target_id, sha256)
                {
                    last_error = DaemonError::Certificates(error).to_string();
                }
                if stop {
                    break;
                }
            }
        }
    }

    if cancel.is_cancelled() {
        return;
    }
    let Ok(mut target) = handle.lock() else {
        return;
    };
    if target.generation != interrupted_generation {
        return;
    }
    if let Some(session) = target.session.as_mut()
        && session.summary.state == SessionState::Reconnecting
        && session.summary.generation == interrupted_generation
    {
        session.summary.state = SessionState::Interrupted;
        session.summary.auth_status = "interrupted".to_owned();
        session.summary.disconnect_reason = Some(last_error.clone());
        let audit = Audit::new("connection_state", "recovery");
        if let Err(error) = session.record(
            &audit,
            "interrupted",
            &format!("recovery stopped: {last_error}"),
            Detail::None,
            TrajectoryCapture::None,
        ) {
            eprintln!("rdp-use-daemon: {error}");
        }
    }
    target.recovery = None;
}

struct Session {
    summary: SessionSummary,
    prefs: ConnectionPrefs,
    tls_fingerprint: Option<Fingerprint>,
    reconnect: ReconnectProfile,
    worker: Option<Worker>,
    observations: Observations,
    trajectory: TrajectoryStore,
}

impl Session {
    /// Turns away an agent action that would collide with the person who has taken
    /// over, and records that it did.
    fn check_control(&mut self, op: &'static str, caller: Caller) -> Result<(), DaemonError> {
        if !self.summary.human_takeover || caller == Caller::LocalOperator {
            return Ok(());
        }
        if let Err(error) = self.record(
            &Audit::new(op, caller.label()),
            "refused",
            "a person has taken over",
            Detail::None,
            TrajectoryCapture::None,
        ) {
            eprintln!("rdp-use-daemon: {error}");
        }
        Err(DaemonError::HumanTakeover)
    }

    fn unavailable_error(&self) -> DaemonError {
        let reason = self
            .summary
            .disconnect_reason
            .clone()
            .unwrap_or_else(|| "worker disconnected".to_owned());
        if self.summary.state == SessionState::Reconnecting {
            DaemonError::SessionReconnecting {
                generation: self.summary.generation,
                reason,
            }
        } else {
            DaemonError::SessionInterrupted {
                generation: self.summary.generation,
                reason,
            }
        }
    }

    fn worker_operation<T>(
        &mut self,
        operation: impl FnOnce(&mut Worker) -> Result<T, WorkerError>,
    ) -> Result<T, (DaemonError, Option<DisconnectCause>)> {
        let Some(worker) = &mut self.worker else {
            return Err((self.unavailable_error(), None));
        };
        match operation(worker) {
            Ok(value) => Ok(value),
            // A disabled clipboard channel leaves the session itself healthy.
            Err(WorkerError::Rejected(WorkerErrorCode::ClipboardDisabled, _)) => {
                Err((DaemonError::ClipboardDisabled, None))
            }
            Err(WorkerError::Rejected(WorkerErrorCode::ClipboardFailed, message)) => {
                Err((DaemonError::ClipboardFailed(message), None))
            }
            Err(error) if error.interrupted() => {
                let cause = error.disconnect_cause();
                Err((
                    DaemonError::SessionInterrupted {
                        generation: self.summary.generation,
                        reason: cause.detail.clone(),
                    },
                    Some(cause),
                ))
            }
            Err(error) => Err((DaemonError::WorkerUnavailable(error.to_string()), None)),
        }
    }

    fn update_geometry(&mut self, width: u32, height: u32) {
        if (self.summary.width, self.summary.height) != (width, height) {
            self.summary.width = width;
            self.summary.height = height;
            self.observations.clear();
        }
    }

    fn probe_companion_status_if_connected(&mut self) {
        if self.summary.state != SessionState::Connected {
            return;
        }
        let Some(worker) = self.worker.as_mut() else {
            return;
        };
        if let Ok(open) = worker.dvc_open(rdp_use_protocol::dvc::DVC_CHANNEL_CONTROL) {
            let status = if open { "ready" } else { "unavailable" };
            self.summary.companion_status = status.to_owned();
        }
    }

    fn observe(
        &mut self,
        caller: Caller,
        request: DesktopObserveRequest,
        mode: ObservationMode,
    ) -> (
        Result<DesktopObserveResponse, DaemonError>,
        Option<DisconnectCause>,
    ) {
        let audit =
            (mode == ObservationMode::Api).then(|| Audit::new("desktop_observe", caller.label()));
        let settle = request.settle_ms.unwrap_or(0).min(MAX_SETTLE_MS);
        let deadline = Instant::now() + Duration::from_millis(settle);
        let mut frame = match self.worker_operation(|worker| worker.observe()?.try_into()) {
            Ok(frame) => frame,
            Err((error, cause)) => return (Err(error), cause),
        };
        while Instant::now() < deadline {
            thread::sleep(
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(PAINT_SAMPLE),
            );
            let next = match self.worker_operation(|worker| worker.observe()?.try_into()) {
                Ok(frame) => frame,
                Err((error, cause)) => return (Err(error), cause),
            };
            if frame == next {
                break;
            }
            frame = next;
        }
        let Frame { width, height, .. } = frame;
        self.update_geometry(width, height);
        let frame_ref = if audit.is_some() && self.trajectory.is_full() {
            match self.trajectory.store_frame(&frame) {
                Ok(frame_ref) => Some(frame_ref),
                Err(error) => return (Err(error.into()), None),
            }
        } else {
            None
        };
        let response = match self.observations.capture(
            caller,
            self.summary.generation,
            self.summary.human_takeover,
            request,
            frame,
            mode,
        ) {
            Ok(response) => response,
            Err(error) => return (Err(error.into()), None),
        };
        if let Some(audit) = audit {
            let (outcome, capture) = if response.unchanged {
                ("unchanged", TrajectoryCapture::Unchanged { frame_ref })
            } else {
                let outcome = if response.baseline_reset {
                    "baseline_reset"
                } else {
                    "captured"
                };
                let capture = TrajectoryCapture::Available(TrajectoryPayload {
                    frame_ref,
                    ..Default::default()
                });
                (outcome, capture)
            };
            if let Err(error) = self.record(
                &audit,
                outcome,
                "desktop observation",
                Detail::from(response.crop),
                capture,
            ) {
                return (Err(error), None);
            }
        }
        (Ok(response), None)
    }

    fn send_input(
        &mut self,
        caller: Caller,
        request: DesktopInputRequest,
        credentials_file: Option<&Path>,
    ) -> (
        Result<DesktopInputResponse, DaemonError>,
        Option<DisconnectCause>,
    ) {
        let audit = Audit::new("desktop_input", caller.label());
        if let Err(error) = self.check_control("desktop_input", caller) {
            return (Err(error), None);
        }
        if self.worker.is_none() {
            return (Err(self.unavailable_error()), None);
        }
        let path = InputPath::RdpClient;
        // `request.actions` is what gets recorded, so secrets go only into this copy.
        let secret_actions = if request
            .actions
            .iter()
            .any(|action| matches!(action, InputAction::TypeSecret { .. }))
        {
            match with_secrets(
                &request.actions,
                credentials_file,
                &self.summary.target_id,
                &self.summary.user,
            ) {
                Ok(actions) => Some(actions),
                Err(error) => return (Err(error), None),
            }
        } else {
            None
        };
        if let Err(error) = validate_actions(secret_actions.as_deref().unwrap_or(&request.actions))
        {
            return (Err(error), None);
        }
        if !self.observations.owns(caller, &request.observation_id) {
            return (Err(DaemonError::StaleObservation), None);
        }
        // The worker does not have a resize notification. Check geometry before delivery.
        let full = self.trajectory.is_full();
        let (width, height, before) = match self.worker_operation(|worker| {
            let frame = worker.observe()?;
            let (width, height) = (frame.width, frame.height);
            if !valid_geometry(width, height) {
                return Err(WorkerError::Protocol);
            }
            let before = full.then(|| Frame::try_from(frame)).transpose()?;
            Ok((width, height, before))
        }) {
            Ok(observed) => observed,
            Err((error, cause)) => return (Err(error), cause),
        };
        self.update_geometry(width, height);
        if !self.observations.owns(caller, &request.observation_id) {
            return (Err(DaemonError::StaleObservation), None);
        }
        if let Err(error) = validate_coordinates(&request.actions, width, height) {
            return (Err(error), None);
        }
        let action_count = request.actions.len();
        let summary = format!("{action_count} desktop actions via RDP client");
        let click = request.actions.iter().find_map(|action| match action {
            InputAction::Click { x, y, .. } | InputAction::DoubleClick { x, y, .. } => {
                Some(ClickPoint {
                    x: *x,
                    y: *y,
                    path,
                    blocked: None,
                })
            }
            _ => None,
        });
        let detail = click.map_or(Detail::None, Detail::Click);
        let capture = match self.input_capture(&request.actions, before.as_ref()) {
            Ok(capture) => capture,
            Err(error) => return (Err(error), None),
        };
        let result_capture = if matches!(&capture, TrajectoryCapture::Withheld) {
            TrajectoryCapture::Withheld
        } else {
            TrajectoryCapture::None
        };
        if let Err(error) = self.record(&audit, "admitted", &summary, detail, capture) {
            return (Err(error), None);
        }
        let Some(worker) = &mut self.worker else {
            return (Err(self.unavailable_error()), None);
        };
        let mut disconnect_cause = None;
        let outcome = match worker.send_input(secret_actions.unwrap_or(request.actions)) {
            Ok(InputDelivery::HandedOff) => BatchOutcome::Completed,
            Ok(InputDelivery::Queued)
            | Err(WorkerError::Rejected(WorkerErrorCode::InputLogFailed, _)) => {
                BatchOutcome::Unknown
            }
            Err(error) if error.interrupted() => {
                disconnect_cause = Some(error.disconnect_cause());
                BatchOutcome::Unknown
            }
            Err(_) => BatchOutcome::Stopped,
        };
        let outcome_label = match outcome {
            BatchOutcome::Completed => "completed",
            BatchOutcome::Stopped => "stopped",
            BatchOutcome::Unknown => "unknown",
        };
        // Once sent, a recording failure must never mask the delivery outcome.
        if let Err(error) = self.record(&audit, outcome_label, &summary, detail, result_capture) {
            eprintln!("rdp-use-daemon: {error}");
        }
        let results = match outcome {
            BatchOutcome::Unknown => Vec::new(),
            BatchOutcome::Completed | BatchOutcome::Stopped => (0..action_count)
                .map(|index| {
                    let status = match (outcome, index) {
                        (BatchOutcome::Completed, _) => ActionStatus::Done,
                        (_, 0) => ActionStatus::Failed,
                        _ => ActionStatus::NotAttempted,
                    };
                    ActionResult {
                        index,
                        status,
                        message: None,
                    }
                })
                .collect(),
        };
        (
            Ok(DesktopInputResponse {
                outcome,
                input_path: path,
                results,
            }),
            disconnect_cause,
        )
    }

    fn dvc_call(
        &mut self,
        caller: Caller,
        op: rdp_use_protocol::dvc::DvcOp,
        request_id: Option<String>,
    ) -> (
        Result<rdp_use_protocol::dvc::DvcResponse, DaemonError>,
        Option<DisconnectCause>,
    ) {
        let req_id = request_id
            .filter(|id| !id.trim().is_empty())
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        let audit = Audit::new(op.name(), caller.label());
        if matches!(op, DvcOp::WindowActivate { .. })
            && let Err(error) = self.check_control(audit.op, caller)
        {
            return (Err(error), None);
        }
        let summary = format!("companion operation on {}", op.channel());
        let recorded_request = self.trajectory.is_full().then(|| recorded_request(&op));
        let request = rdp_use_protocol::dvc::DvcRequest {
            version: rdp_use_protocol::dvc::DVC_PROTOCOL_VERSION,
            channel_epoch: 1,
            request_id: req_id,
            caller: caller.label().to_owned(),
            op,
        };
        let Some(worker) = &mut self.worker else {
            return (Err(self.unavailable_error()), None);
        };
        let response = match worker.dvc_call(request) {
            Ok(response) => response,
            Err(error) if error.interrupted() => {
                let cause = error.disconnect_cause();
                return (
                    Err(DaemonError::SessionInterrupted {
                        generation: self.summary.generation,
                        reason: cause.detail.clone(),
                    }),
                    Some(cause),
                );
            }
            Err(error) => return (Err(DaemonError::WorkerUnavailable(error.to_string())), None),
        };
        let outcome = match &response.payload {
            rdp_use_protocol::dvc::DvcPayload::Ok { .. } => "completed",
            rdp_use_protocol::dvc::DvcPayload::Error { .. } => "error",
        };
        if is_idle_poll(&audit, caller, &response.payload) {
            return (Ok(response), None);
        }
        let capture = recorded_request.map_or(TrajectoryCapture::Withheld, |request| {
            TrajectoryCapture::Available(TrajectoryPayload {
                request: Some(request),
                response: Some(recorded_response(audit.op, &response.payload)),
                ..Default::default()
            })
        });
        let _ = self.record(&audit, outcome, &summary, Detail::None, capture);
        (Ok(response), None)
    }

    /// Withheld unless this is a full recording.
    fn clipboard_capture(text: Option<String>) -> TrajectoryCapture {
        text.map_or(TrajectoryCapture::Withheld, |text| {
            TrajectoryCapture::Available(TrajectoryPayload {
                clipboard_text: Some(text),
                ..Default::default()
            })
        })
    }

    fn clipboard_read(
        &mut self,
        caller: Caller,
    ) -> (
        Result<ClipboardReadResponse, DaemonError>,
        Option<DisconnectCause>,
    ) {
        let audit = Audit::new("clipboard_read", caller.label());
        if let Err(error) = self.check_control("clipboard_read", caller) {
            return (Err(error), None);
        }
        let (text, cached) = match self.worker_operation(Worker::clipboard_read) {
            Ok(read) => read,
            Err((error, cause)) => {
                self.record_clipboard_disabled(&audit, &error);
                return (Err(error), cause);
            }
        };
        let (outcome, source) = if cached {
            ("cached", "cached")
        } else {
            ("completed", "guest")
        };
        let summary = format!("read {} clipboard bytes from {source}", text.len());
        let capture = Self::clipboard_capture(self.trajectory.is_full().then(|| text.clone()));
        if let Err(error) = self.record(&audit, outcome, &summary, Detail::None, capture) {
            return (Err(error), None);
        }
        (Ok(ClipboardReadResponse { text, cached }), None)
    }

    fn clipboard_write(
        &mut self,
        caller: Caller,
        text: String,
    ) -> (
        Result<ClipboardWriteResponse, DaemonError>,
        Option<DisconnectCause>,
    ) {
        let audit = Audit::new("clipboard_write", caller.label());
        if let Err(error) = self.check_control("clipboard_write", caller) {
            return (Err(error), None);
        }
        if text.len() > MAX_CLIPBOARD_BYTES || json_string_len(&text) > CLIPBOARD_IPC_TEXT_BUDGET {
            return (
                Err(DaemonError::InvalidRequest(
                    "clipboard text must be at most 512 KiB",
                )),
                None,
            );
        }
        if text.as_bytes().contains(&0) {
            return (
                Err(DaemonError::InvalidRequest(
                    "clipboard text must not contain NUL bytes",
                )),
                None,
            );
        }
        let capture = Self::clipboard_capture(self.trajectory.is_full().then(|| text.clone()));
        let (announced, bytes) = match self.worker_operation(|worker| worker.clipboard_write(text))
        {
            Ok(written) => written,
            Err((error, cause)) => {
                self.record_clipboard_disabled(&audit, &error);
                return (Err(error), cause);
            }
        };
        let summary = format!("announced {bytes} clipboard bytes to guest");
        // Once announced, a recording failure must never mask the outcome.
        if let Err(error) = self.record(
            &audit,
            if announced { "completed" } else { "unknown" },
            &summary,
            Detail::None,
            capture,
        ) {
            eprintln!("rdp-use-daemon: {error}");
        }
        (Ok(ClipboardWriteResponse { announced, bytes }), None)
    }

    fn record_clipboard_disabled(&mut self, audit: &Audit, error: &DaemonError) {
        if matches!(error, DaemonError::ClipboardDisabled)
            && let Err(error) = self.record(
                audit,
                "disabled",
                "RDP clipboard channel disabled",
                Detail::None,
                TrajectoryCapture::None,
            )
        {
            eprintln!("rdp-use-daemon: {error}");
        }
    }

    /// `before` is the desktop just before delivery, present in a full recording.
    fn input_capture(
        &self,
        actions: &[InputAction],
        before: Option<&Frame>,
    ) -> Result<TrajectoryCapture, DaemonError> {
        if let Some(before) = before {
            return Ok(TrajectoryCapture::Available(TrajectoryPayload {
                frame_ref: Some(self.trajectory.store_frame(before)?),
                actions: actions.to_vec(),
                ..Default::default()
            }));
        }
        let typed = actions.iter().any(|action| {
            matches!(
                action,
                InputAction::Type { .. } | InputAction::TypeSecret { .. }
            )
        });
        Ok(if typed {
            TrajectoryCapture::Withheld
        } else {
            TrajectoryCapture::None
        })
    }

    fn record(
        &mut self,
        audit: &Audit,
        outcome: &str,
        summary: &str,
        detail: Detail,
        capture: TrajectoryCapture,
    ) -> Result<(), DaemonError> {
        let metadata = TrajectoryMetadata {
            seq: 0,
            timestamp_ms: milliseconds(
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default(),
            ),
            op: audit.op.to_owned(),
            caller: audit.caller.to_owned(),
            target_id: self.summary.target_id.clone(),
            generation: self.summary.generation,
            request_id: Some(audit.id.clone()),
            duration_ms: milliseconds(audit.started.elapsed()),
            outcome: outcome.to_owned(),
            summary: summary.to_owned(),
            click: match detail {
                Detail::Click(click) => Some(click),
                _ => None,
            },
            crop: match detail {
                Detail::Crop(crop) => Some(crop),
                _ => None,
            },
        };
        self.trajectory.append(metadata, capture)?;
        Ok(())
    }
}

/// A terminal read that found nothing new, or the viewer refreshing its list, is
/// polling rather than a step.
fn is_idle_poll(audit: &Audit, caller: Caller, payload: &DvcPayload) -> bool {
    let DvcPayload::Ok { result } = payload else {
        return false;
    };
    match audit.op {
        "terminal_read" => result["data"] == "" && result["closed"] != true,
        "terminal_list" => caller == Caller::LocalOperator,
        _ => false,
    }
}

/// The operation as a full recording keeps it: without environment values, which
/// often hold tokens, and without file contents.
fn recorded_request(op: &DvcOp) -> serde_json::Value {
    let mut request = serde_json::to_value(op).unwrap_or_default();
    if let DvcOp::CommandRun { env, .. } = op {
        request["env"] = env.keys().map(String::as_str).collect();
    }
    if let Some(request) = request.as_object_mut() {
        request.remove("dataBase64");
    }
    request
}

fn recorded_response(op: &str, payload: &DvcPayload) -> serde_json::Value {
    let mut response = serde_json::to_value(payload).unwrap_or_default();
    if let Some(result) = response.get_mut("result").and_then(|v| v.as_object_mut()) {
        result.remove("dataBase64");
        if op == "file_read" {
            result.remove("data");
        }
    }
    response
}

/// Bytes serde_json uses to encode `text` as a JSON string.
fn json_string_len(text: &str) -> usize {
    text.bytes()
        .map(|byte| match byte {
            b'"' | b'\\' | b'\n' | b'\r' | b'\t' | 0x08 | 0x0c => 2,
            0x00..=0x1f => 6,
            _ => 1,
        })
        .sum::<usize>()
        + 2
}

fn milliseconds(duration: Duration) -> u64 {
    duration.as_millis().try_into().unwrap_or(u64::MAX)
}

#[derive(Clone, Copy)]
enum Detail {
    None,
    Click(ClickPoint),
    Crop(Rect),
}

impl From<Option<Rect>> for Detail {
    fn from(crop: Option<Rect>) -> Self {
        crop.map_or(Self::None, Self::Crop)
    }
}

struct Audit {
    op: &'static str,
    caller: &'static str,
    id: String,
    started: Instant,
}

impl Audit {
    fn new(op: &'static str, caller: &'static str) -> Self {
        Self {
            op,
            caller,
            id: Uuid::new_v4().to_string(),
            started: Instant::now(),
        }
    }
}

fn validate_actions(actions: &[InputAction]) -> Result<(), DaemonError> {
    if actions.is_empty() || actions.len() > MAX_ACTIONS {
        return Err(DaemonError::InvalidRequest(
            "input batch must contain 1–128 actions",
        ));
    }
    let mut text_bytes = 0usize;
    let mut wait_ms = 0u64;
    for action in actions {
        match action {
            InputAction::Key { key } if key.trim().is_empty() || key.len() > 128 => {
                return Err(DaemonError::InvalidRequest(
                    "key name must contain 1–128 bytes",
                ));
            }
            InputAction::Key { key } => text_bytes = text_bytes.saturating_add(key.len()),
            InputAction::Type { text } => text_bytes = text_bytes.saturating_add(text.len()),
            InputAction::Wait { ms } => wait_ms = wait_ms.saturating_add(*ms),
            _ => (),
        }
    }
    if text_bytes > MAX_ACTION_TEXT_BYTES || wait_ms > MAX_BATCH_WAIT_MS {
        return Err(DaemonError::InvalidRequest(
            "input batch exceeds text or wait limits",
        ));
    }
    Ok(())
}

fn validate_coordinates(
    actions: &[InputAction],
    width: u32,
    height: u32,
) -> Result<(), DaemonError> {
    let in_bounds = |x, y| x < width && y < height;
    let valid = actions.iter().all(|action| match *action {
        InputAction::Click { x, y, .. }
        | InputAction::DoubleClick { x, y, .. }
        | InputAction::Scroll { x, y, .. } => in_bounds(x, y),
        InputAction::Drag {
            from_x,
            from_y,
            to_x,
            to_y,
            ..
        } => in_bounds(from_x, from_y) && in_bounds(to_x, to_y),
        _ => true,
    });
    if !valid {
        return Err(DaemonError::InvalidRequest(
            "input coordinates are outside the desktop",
        ));
    }
    Ok(())
}
