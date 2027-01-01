use std::{
    env,
    ffi::OsString,
    fmt::Debug,
    fs,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use axum::{http::StatusCode, response::IntoResponse};
use rdp_use_daemon::{
    Caller, DaemonConfig, DaemonCore, DaemonError, OpenSessionRequest, WorkerConfig,
};
use rdp_use_protocol::{
    BatchOutcome, CanonicalTarget, DesktopInputRequest, DesktopObserveRequest,
    DesktopObserveResponse, InputAction, MouseButton, RecordingDetail, Rect, SessionState,
    dvc::{DvcErrorCode, DvcOp, DvcPayload, TerminalHolder},
    ipc::DirectRdpAuth,
};
use serde_json::Value;
use uuid::Uuid;

struct Beacon(&'static str, &'static str);

impl Beacon {
    #[track_caller]
    fn check(&self, condition: bool, contract: &str) {
        assert!(
            condition,
            "[BEACON FAILED: {} / {}] {contract}",
            self.0, self.1
        );
    }

    #[track_caller]
    fn require<T, E: Debug>(&self, result: Result<T, E>, step: &str) -> T {
        match result {
            Ok(value) => value,
            Err(error) => panic!("[BEACON FAILED: {} / {}] {step}: {error:?}", self.0, self.1),
        }
    }
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(beacon: &Beacon) -> Self {
        let path = env::temp_dir().join(format!("rdp-use-beacon-{}", Uuid::new_v4()));
        beacon.require(fs::create_dir(&path), "create temporary test directory");
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn worker_binary(beacon: &Beacon) -> PathBuf {
    let name = format!("rdp-worker{}", env::consts::EXE_SUFFIX);
    let path = if let Some(path) = env::var_os("RDP_USE_WORKER_BIN") {
        PathBuf::from(path)
    } else {
        let test = beacon.require(env::current_exe(), "locate the contract beacon executable");
        test.ancestors()
            .skip(1)
            .map(|dir| dir.join(&name))
            .find(|candidate| candidate.is_file())
            .unwrap_or_else(|| {
                test.parent()
                    .and_then(Path::parent)
                    .map_or_else(|| PathBuf::from(&name), |dir| dir.join(&name))
            })
    };
    beacon.check(
        path.is_file(),
        &format!(
            "worker binary not found at {}; build `rdp-worker` or set RDP_USE_WORKER_BIN",
            path.display(),
        ),
    );
    path
}

fn daemon(beacon: &Beacon, scratch: &Scratch, options: Vec<OsString>) -> DaemonCore {
    daemon_with_recovery(beacon, scratch, options, false, Vec::new())
}

fn daemon_with_recovery(
    beacon: &Beacon,
    scratch: &Scratch,
    options: Vec<OsString>,
    auto_reconnect: bool,
    recovery_backoffs: Vec<Duration>,
) -> DaemonCore {
    DaemonCore::new(DaemonConfig {
        auto_reconnect,
        recovery_backoffs,
        ..daemon_config(beacon, scratch, options)
    })
}

fn daemon_config(beacon: &Beacon, scratch: &Scratch, options: Vec<OsString>) -> DaemonConfig {
    let mut args = vec!["--backend".into(), "mock".into()];
    args.extend(options);
    DaemonConfig {
        worker: WorkerConfig {
            binary: worker_binary(beacon),
            args,
            bootstrap_drive_dir: None,
        },
        recording_dir: scratch.0.join("recordings"),
        ..DaemonConfig::default()
    }
}

fn request(beacon: &Beacon, user: &str, force: bool) -> OpenSessionRequest {
    let target = beacon.require(
        CanonicalTarget::parse("direct-rdp://mock.invalid:3389"),
        "canonical target",
    );
    let mut request = OpenSessionRequest::new(target, user.to_owned());
    request.width = Some(64);
    request.height = Some(48);
    request.direct_auth = Some(DirectRdpAuth {
        username: user.to_owned(),
        password: "test-password".to_owned(),
        domain: None,
    });
    request.force = force;
    request
}

fn observation(
    beacon: &Beacon,
    core: &DaemonCore,
    target: &CanonicalTarget,
    generation: u64,
    since: Option<String>,
) -> DesktopObserveResponse {
    beacon.require(
        core.observe(
            target,
            generation,
            Caller::LocalOperator,
            DesktopObserveRequest {
                since,
                ..Default::default()
            },
        ),
        "observe desktop through the real worker",
    )
}

fn input(observation: &DesktopObserveResponse, action: InputAction) -> DesktopInputRequest {
    DesktopInputRequest {
        observation_id: observation.observation_id.clone(),
        generation: observation.generation,
        actions: vec![action],
    }
}

fn click() -> InputAction {
    InputAction::Click {
        x: 19,
        y: 10,
        button: MouseButton::Left,
    }
}

/// Every raw JSONL byte the daemon wrote for this test, archived generations included.
fn trajectory_bytes(beacon: &Beacon, scratch: &Scratch) -> Vec<u8> {
    let mut bytes = Vec::new();
    let entries = beacon.require(
        fs::read_dir(scratch.0.join("recordings")),
        "list on-disk recordings",
    );
    for entry in entries {
        let events = beacon
            .require(entry, "read recording directory entry")
            .path()
            .join("events.jsonl");
        bytes.extend(beacon.require(fs::read(events), "read raw trajectory JSONL"));
    }
    bytes
}

fn trajectory_json(beacon: &Beacon, bytes: &[u8]) -> Vec<Value> {
    beacon.require(
        serde_json::Deserializer::from_slice(bytes)
            .into_iter::<Value>()
            .collect::<Result<Vec<_>, _>>(),
        "decode on-disk JSONL metadata",
    )
}

fn mentions(bytes: &[u8], needle: &str) -> bool {
    bytes
        .windows(needle.len())
        .any(|window| window == needle.as_bytes())
}

fn field<'a>(event: &'a Value, key: &str) -> Option<&'a str> {
    event.get(key).and_then(Value::as_str)
}

/// A companion operation through the real daemon -> worker IPC -> guest companion path.
/// Daemon-level rejection fails the beacon; companion-level rejection is returned.
fn dvc(
    beacon: &Beacon,
    core: &DaemonCore,
    target: &CanonicalTarget,
    caller: Caller,
    op: DvcOp,
    request_id: Option<&str>,
) -> Result<Value, DvcErrorCode> {
    let response = beacon.require(
        core.dvc_call(target, caller, op, request_id.map(str::to_owned)),
        "dispatch companion operation through the daemon",
    );
    match response.payload {
        DvcPayload::Ok { result } => Ok(result),
        DvcPayload::Error { code, .. } => Err(code),
    }
}

#[test]
fn worker_crash_isolation_and_no_replay() {
    let beacon = Beacon("session-transport-isolation", "freerdp-worker-isolation");
    let scratch = Scratch::new(&beacon);
    let input_log = scratch.0.join("receiver.jsonl");
    let core = daemon(
        &beacon,
        &scratch,
        vec![
            "--crash-on-input".into(),
            "--input-log".into(),
            input_log.as_os_str().to_owned(),
        ],
    );
    let first = beacon.require(
        core.open_session(request(&beacon, "alice", false)),
        "open first worker",
    );
    let target = &first.target_id;
    let observed = observation(&beacon, &core, target, first.generation, None);
    let sent = core.send_input(target, Caller::LocalOperator, input(&observed, click()));
    beacon.check(
        matches!(sent, Ok(result) if result.outcome == BatchOutcome::Unknown),
        "crash before ACK must not report confirmed delivery",
    );
    let interrupted = beacon.require(
        core.session(target),
        "daemon remains available after worker crash",
    );
    beacon.check(
        interrupted.state == SessionState::Interrupted,
        "crashed worker leaves the session interrupted",
    );

    let before = beacon.require(fs::read(&input_log), "read initial receiver-side delivery");
    let received: Vec<InputAction> = beacon.require(
        serde_json::Deserializer::from_slice(&before)
            .into_iter()
            .collect::<Result<_, _>>(),
        "decode receiver-side delivery independently of daemon",
    );
    beacon.check(
        received == [click()],
        "receiver handled the original input exactly once before crashing",
    );

    let next = beacon.require(
        core.open_session(request(&beacon, "alice", false)),
        "reopen interrupted session on a fresh worker",
    );
    beacon.check(
        next.state == SessionState::Connected && next.generation > first.generation,
        "reconnect must start a new connected generation",
    );
    let frame = observation(&beacon, &core, target, next.generation, None);
    beacon.check(
        frame.png_base64.is_some(),
        "replacement worker still responds after reconnect",
    );
    let after = beacon.require(
        fs::read(&input_log),
        "read receiver delivery after reconnect",
    );
    beacon.check(
        after == before,
        "zero unacknowledged inputs may be replayed on reconnect",
    );
}

#[test]
fn single_active_user_conflict_and_force() {
    let beacon = Beacon("session-connection-lifecycle", "freerdp-worker-isolation");
    let scratch = Scratch::new(&beacon);
    let core = daemon(&beacon, &scratch, Vec::new());
    let first = beacon.require(
        core.open_session(request(&beacon, "alice", false)),
        "open session for alice",
    );
    let target = &first.target_id;
    let old_frame = observation(&beacon, &core, target, first.generation, None);
    let reused = beacon.require(
        core.open_session(request(&beacon, "alice", false)),
        "reopen for alice with compatible preferences",
    );
    beacon.check(
        reused.generation == first.generation,
        "same target and user reuse the active generation",
    );
    let mut incompatible = request(&beacon, "alice", false);
    incompatible.width = Some(80);
    beacon.check(
        matches!(
            core.open_session(incompatible),
            Err(DaemonError::PreferenceConflict)
        ),
        "same-user reuse may not change startup geometry",
    );
    let conflict = beacon.require(
        core.open_session(request(&beacon, "bob", false))
            .err()
            .ok_or("second user was admitted"),
        "reject bob while alice is connected",
    );
    beacon.check(matches!(
        &conflict,
        DaemonError::SessionConflict { active_user, active_target_id, generation }
            if active_user == "alice" && active_target_id == target && *generation == first.generation
    ), "conflict identifies alice, the active target, and its generation");
    beacon.check(
        conflict.into_response().status() == StatusCode::CONFLICT,
        "session conflict maps to HTTP 409",
    );

    let next = beacon.require(
        core.open_session(request(&beacon, "bob", true)),
        "force a switch to bob",
    );
    let sessions = beacon.require(core.sessions(), "list sessions after forced switch");
    beacon.check(
        sessions.as_slice() == std::slice::from_ref(&next)
            && next.user == "bob"
            && next.state == SessionState::Connected,
        "only bob remains connected",
    );
    beacon.check(
        next.generation == first.generation + 1,
        "forced replacement increments generation",
    );
    let events = beacon.require(
        core.events(target),
        "read archived and current lifecycle events",
    );
    let closed = events.iter().position(|event| {
        event.metadata.generation == first.generation
            && event.metadata.op == "connection_close"
            && event.metadata.outcome == "closed"
    });
    let opened = events.iter().position(|event| {
        event.metadata.generation == next.generation
            && event.metadata.op == "connection_open"
            && event.metadata.outcome == "connected"
    });
    beacon.check(
        matches!((closed, opened), (Some(closed), Some(opened)) if closed < opened),
        "alice's worker is closed before bob's connection opens",
    );
    let stale = core.observe(
        target,
        first.generation,
        Caller::LocalOperator,
        DesktopObserveRequest::default(),
    );
    beacon.check(matches!(stale, Err(DaemonError::StaleGeneration { requested, current }) if requested == first.generation && current == next.generation), "desktop_observe rejects the old generation");
    let stale = core.send_input(target, Caller::LocalOperator, input(&old_frame, click()));
    beacon.check(matches!(stale, Err(DaemonError::StaleGeneration { requested, current }) if requested == first.generation && current == next.generation), "desktop_input rejects the old generation");
}

#[test]
fn trajectory_metadata_only_default() {
    const SENTINEL: &str = "SUPER_SECRET_PASSWORD_99123";
    let beacon = Beacon("trajectory-event-store", "session-event-trajectory-store");
    let scratch = Scratch::new(&beacon);
    let core = daemon(&beacon, &scratch, Vec::new());
    let session = beacon.require(
        core.open_session(request(&beacon, "alice", false)),
        "open session with default retention",
    );
    let target = &session.target_id;
    let observed = observation(&beacon, &core, target, session.generation, None);
    let action = InputAction::Type {
        text: SENTINEL.to_owned(),
    };
    let result = beacon.require(
        core.send_input(target, Caller::LocalOperator, input(&observed, action)),
        "dispatch typed input",
    );
    beacon.check(
        result.outcome == BatchOutcome::Completed,
        "typed input was handed to the worker",
    );

    let path = beacon.require(core.trajectory_path(target), "locate session JSONL on disk");
    let bytes = beacon.require(fs::read(path), "read raw session JSONL on disk");
    beacon.check(
        !bytes
            .windows(SENTINEL.len())
            .any(|window| window == SENTINEL.as_bytes()),
        "typed text must occur zero times in the raw trajectory",
    );
    let events = beacon.require(
        serde_json::Deserializer::from_slice(&bytes)
            .into_iter::<Value>()
            .collect::<Result<Vec<_>, _>>(),
        "decode on-disk JSONL metadata",
    );
    beacon.check(
        events.iter().any(|event| {
            event.get("op").and_then(Value::as_str) == Some("desktop_input")
                && event
                    .get("seq")
                    .and_then(Value::as_u64)
                    .is_some_and(|seq| seq > 0)
                && event
                    .get("outcome")
                    .and_then(Value::as_str)
                    .is_some_and(|outcome| !outcome.is_empty())
                && event.get("payloadStatus").and_then(Value::as_str) == Some("withheld")
        }),
        "input metadata and the explicit withheld status must be recorded on disk",
    );
}

#[test]
fn desktop_observe_delta_and_baseline_reset() {
    let beacon = Beacon(
        "desktop-observe-and-input",
        "desktop-observation-primitives",
    );
    let scratch = Scratch::new(&beacon);
    let core = daemon(&beacon, &scratch, Vec::new());
    let first = beacon.require(
        core.open_session(request(&beacon, "alice", false)),
        "open the initial session",
    );
    let target = &first.target_id;
    let baseline = observation(&beacon, &core, target, first.generation, None);
    beacon.check(
        baseline.png_base64.is_some() && baseline.crop.is_none(),
        "initial observation includes a full desktop PNG",
    );
    let unchanged = observation(
        &beacon,
        &core,
        target,
        first.generation,
        Some(baseline.observation_id.clone()),
    );
    beacon.check(
        unchanged.unchanged && !unchanged.baseline_reset && unchanged.png_base64.is_none(),
        "an identical frame returns unchanged without another image",
    );
    let foreign_baseline = beacon.require(
        core.observe(
            target,
            first.generation,
            Caller::Agent,
            DesktopObserveRequest {
                since: Some(baseline.observation_id.clone()),
                ..Default::default()
            },
        ),
        "resolve another caller's baseline",
    );
    beacon.check(
        foreign_baseline.baseline_reset && foreign_baseline.png_base64.is_some(),
        "a baseline ID may not be reused by a different caller",
    );
    let region = Rect {
        x: 4,
        y: 4,
        width: 12,
        height: 12,
    };
    let local = beacon.require(
        core.observe(
            target,
            first.generation,
            Caller::LocalOperator,
            DesktopObserveRequest {
                region: Some(region),
                ..Default::default()
            },
        ),
        "capture a local region without resizing",
    );
    beacon.check(
        local.crop == Some(region)
            && (local.width, local.height) == (baseline.width, baseline.height),
        "local crop retains full-desktop geometry",
    );

    let result = beacon.require(
        core.send_input(target, Caller::LocalOperator, input(&baseline, click())),
        "change the mock receiver's framebuffer",
    );
    beacon.check(
        result.outcome == BatchOutcome::Completed,
        "worker confirms input handoff before measuring the pixels",
    );
    let delta = observation(
        &beacon,
        &core,
        target,
        first.generation,
        Some(baseline.observation_id.clone()),
    );
    beacon.check(
        !delta.unchanged
            && !delta.baseline_reset
            && delta.png_base64.is_some()
            && delta.crop
                == Some(Rect {
                    x: 0,
                    y: 0,
                    width: 8,
                    height: 8,
                }),
        "delta contains only the mock receiver's changed pixel rectangle",
    );
    let local_delta = beacon.require(
        core.observe(
            target,
            first.generation,
            Caller::LocalOperator,
            DesktopObserveRequest {
                region: Some(region),
                since: Some(local.observation_id),
                ..Default::default()
            },
        ),
        "compute a delta within a local region",
    );
    beacon.check(
        local_delta.crop
            == Some(Rect {
                x: 4,
                y: 4,
                width: 4,
                height: 4,
            }),
        "local delta is clipped to the region and uses full-desktop coordinates",
    );

    let next = beacon.require(
        core.open_session(request(&beacon, "alice", true)),
        "force a reconnect for the same user",
    );
    beacon.check(
        next.generation > first.generation,
        "forced reconnect advances generation even for the same user",
    );
    let reset = observation(
        &beacon,
        &core,
        target,
        next.generation,
        Some(baseline.observation_id),
    );
    beacon.check(
        reset.baseline_reset
            && !reset.unchanged
            && reset.crop.is_none()
            && reset.png_base64.is_some()
            && (reset.width, reset.height) == (next.width, next.height),
        "prior-generation baseline resets to a full PNG",
    );
}

#[test]
fn bounded_auto_recovery_advances_generation_without_input_replay() {
    let beacon = Beacon("session-connection-lifecycle", "freerdp-worker-isolation");
    let scratch = Scratch::new(&beacon);
    let input_log = scratch.0.join("receiver.jsonl");
    let core = daemon_with_recovery(
        &beacon,
        &scratch,
        vec![
            "--crash-on-input".into(),
            "--input-log".into(),
            input_log.as_os_str().to_owned(),
        ],
        true,
        vec![Duration::from_millis(60), Duration::from_millis(120)],
    );
    let first = beacon.require(
        core.open_session(request(&beacon, "alice", false)),
        "open first generation",
    );
    let target = &first.target_id;
    let observed = observation(&beacon, &core, target, first.generation, None);
    let sent = core.send_input(target, Caller::LocalOperator, input(&observed, click()));
    beacon.check(
        matches!(sent, Ok(result) if result.outcome == BatchOutcome::Unknown),
        "crash before ACK reports unknown delivery outcome",
    );
    let after_crash = beacon.require(core.session(target), "read session immediately after crash");
    beacon.check(
        matches!(
            after_crash.state,
            SessionState::Reconnecting | SessionState::Connected
        ),
        "transient worker crash enters bounded auto-recovery",
    );

    let deadline = Instant::now() + Duration::from_secs(5);
    let recovered = loop {
        let current = beacon.require(core.session(target), "poll recovered session state");
        if current.state == SessionState::Connected && current.generation > first.generation {
            break current;
        }
        beacon.check(
            Instant::now() < deadline,
            "session must recover to Connected on a new generation within deadline",
        );
        thread::sleep(Duration::from_millis(20));
    };
    beacon.check(
        recovered.generation == first.generation + 1 && recovered.disconnect_reason.is_none(),
        "auto-recovery increments generation and clears disconnect_reason",
    );
    let stale = core.observe(
        target,
        first.generation,
        Caller::LocalOperator,
        DesktopObserveRequest::default(),
    );
    beacon.check(
        matches!(stale, Err(DaemonError::StaleGeneration { requested, current })
            if requested == first.generation && current == recovered.generation),
        "prior generation remains fenced after auto-recovery",
    );
    let fresh = observation(&beacon, &core, target, recovered.generation, None);
    beacon.check(
        fresh.png_base64.is_some(),
        "recovered worker serves fresh desktop frames",
    );
    let bytes = beacon.require(fs::read(&input_log), "read receiver log after recovery");
    let received: Vec<InputAction> = beacon.require(
        serde_json::Deserializer::from_slice(&bytes)
            .into_iter()
            .collect::<Result<_, _>>(),
        "decode receiver log",
    );
    beacon.check(
        received == [click()],
        "auto-recovery must never replay unacknowledged input",
    );
}

#[test]
fn opening_without_credentials_leaves_the_session_and_its_recovery_alone() {
    let beacon = Beacon("session-discovery-and-auth", "agent-operator-by-default");
    let scratch = Scratch::new(&beacon);
    let core = daemon_with_recovery(
        &beacon,
        &scratch,
        vec!["--crash-on-input".into()],
        true,
        vec![Duration::from_millis(500)],
    );
    let first = beacon.require(
        core.open_session(request(&beacon, "alice", false)),
        "a person opens a session with a password",
    );
    let target = &first.target_id;
    let refused = |force| {
        let mut open = request(&beacon, "alice", force);
        open.direct_auth = None;
        matches!(
            core.open_session_as(open, Caller::Agent),
            Err(DaemonError::DirectCredentialsRequired)
        )
    };
    beacon.check(
        refused(true),
        "the agent cannot replace a session that it has no credentials for",
    );
    let observed = observation(&beacon, &core, target, first.generation, None);
    let _ = core.send_input(target, Caller::LocalOperator, input(&observed, click()));
    beacon.check(refused(false), "nor open it again while it is reconnecting");
    let deadline = Instant::now() + Duration::from_secs(5);
    while beacon
        .require(core.session(target), "the session still exists")
        .generation
        == first.generation
    {
        beacon.check(Instant::now() < deadline, "the recovery went on");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn non_retryable_preemption_stops_recovery_and_reports_reason() {
    let beacon = Beacon("session-connection-lifecycle", "freerdp-worker-isolation");
    let scratch = Scratch::new(&beacon);
    let core = daemon_with_recovery(
        &beacon,
        &scratch,
        vec!["--disconnect-on-observe".into(), "preempted".into()],
        true,
        vec![Duration::from_millis(20), Duration::from_millis(40)],
    );
    let first = beacon.require(
        core.open_session(request(&beacon, "alice", false)),
        "open session",
    );
    let target = &first.target_id;
    let _ = observation(&beacon, &core, target, first.generation, None);
    let second = core.observe(
        target,
        first.generation,
        Caller::LocalOperator,
        DesktopObserveRequest::default(),
    );
    beacon.check(
        matches!(&second, Err(DaemonError::SessionInterrupted { generation, reason })
            if *generation == first.generation && reason.contains("ERRINFO_DISCONNECTED_BY_OTHER_CONNECTION")),
        "preemption immediately reports SessionInterrupted with FreeRDP disconnect reason",
    );
    let summary = beacon.require(core.session(target), "read session after preemption");
    beacon.check(
        summary.state == SessionState::Interrupted
            && summary.generation == first.generation
            && summary
                .disconnect_reason
                .as_deref()
                .is_some_and(|r| r.contains("0x00000005")),
        "preemption does not auto-reconnect and preserves disconnect_reason",
    );
}

#[test]
fn close_cancels_and_drains_in_flight_recovery() {
    let beacon = Beacon("session-connection-lifecycle", "freerdp-worker-isolation");
    let scratch = Scratch::new(&beacon);
    let core = daemon_with_recovery(
        &beacon,
        &scratch,
        vec!["--disconnect-on-observe".into(), "disconnected".into()],
        true,
        vec![Duration::from_secs(30)],
    );
    let first = beacon.require(
        core.open_session(request(&beacon, "alice", false)),
        "open session",
    );
    let target = &first.target_id;
    let _ = observation(&beacon, &core, target, first.generation, None);
    let second = core.observe(
        target,
        first.generation,
        Caller::LocalOperator,
        DesktopObserveRequest::default(),
    );
    beacon.check(
        matches!(second, Err(DaemonError::SessionReconnecting { generation, .. })
            if generation == first.generation),
        "transient disconnect enters SessionReconnecting with explicit retryable error",
    );
    let started = Instant::now();
    beacon.require(
        core.close_session(target, Caller::LocalOperator),
        "close session while recovery backoff is sleeping",
    );
    beacon.check(
        started.elapsed() < Duration::from_secs(2),
        "close_session must cancel and drain recovery promptly instead of waiting 30s",
    );
    beacon.check(
        matches!(core.session(target), Err(DaemonError::SessionNotFound)),
        "closed session is removed after draining recovery",
    );
}

#[test]
fn clipboard_roundtrip_disabled_channel_and_metadata_only_privacy() {
    const AGENT_SECRET: &str = "CLIPBOARD_AGENT_SECRET_7f3a91";
    const OPERATOR_SECRET: &str = "CLIPBOARD_OPERATOR_SECRET_55e0";
    const BLOCKED_SECRET: &str = "CLIPBOARD_BLOCKED_SECRET_c2d8";
    let beacon = Beacon(
        "desktop-windows-uia-and-clipboard",
        "session-event-trajectory-store",
    );
    let scratch = Scratch::new(&beacon);
    let core = daemon(&beacon, &scratch, Vec::new());
    let mut open = request(&beacon, "alice", false);
    open.clipboard = Some(true);
    let session = beacon.require(core.open_session(open), "open clipboard-enabled session");
    let target = &session.target_id;

    let written = beacon.require(
        core.clipboard_write(target, Caller::Agent, AGENT_SECRET.to_owned()),
        "agent announces clipboard text",
    );
    beacon.check(
        written.announced && written.bytes == AGENT_SECRET.len(),
        "clipboard_write announces exactly the written bytes",
    );
    let read = beacon.require(
        core.clipboard_read(target, Caller::Agent),
        "read the guest clipboard back",
    );
    beacon.check(
        read.text == AGENT_SECRET,
        "clipboard_read returns the text announced over redirection",
    );

    beacon.check(
        matches!(
            core.clipboard_write(target, Caller::Agent, "before\0after".to_owned()),
            Err(DaemonError::InvalidRequest(_))
        ),
        "clipboard text with an embedded NUL is rejected before dispatch",
    );
    beacon.check(
        matches!(
            core.clipboard_write(target, Caller::Agent, "x".repeat(512 * 1024 + 1)),
            Err(DaemonError::InvalidRequest(_))
        ),
        "clipboard text above 512 KiB is rejected before dispatch",
    );
    let untouched = beacon.require(
        core.clipboard_read(target, Caller::Agent),
        "read clipboard after rejected writes",
    );
    beacon.check(
        untouched.text == AGENT_SECRET,
        "rejected writes never reach the guest clipboard",
    );

    beacon.check(
        matches!(
            core.set_takeover(target, Caller::Agent, true),
            Err(DaemonError::Forbidden)
        ),
        "an agent cannot claim human takeover",
    );
    beacon.require(
        core.set_takeover(target, Caller::LocalOperator, true),
        "local operator takes over",
    );
    beacon.check(
        matches!(
            core.clipboard_write(target, Caller::Agent, BLOCKED_SECRET.to_owned()),
            Err(DaemonError::HumanTakeover)
        ),
        "human takeover blocks agent clipboard writes",
    );
    let unchanged = beacon.require(
        core.clipboard_read(target, Caller::LocalOperator),
        "read clipboard after the blocked agent write",
    );
    beacon.check(
        unchanged.text == AGENT_SECRET,
        "a takeover-blocked agent write never reaches the guest clipboard",
    );
    let operator = beacon.require(
        core.clipboard_write(target, Caller::LocalOperator, OPERATOR_SECRET.to_owned()),
        "operator writes the clipboard during takeover",
    );
    beacon.check(operator.announced, "operator clipboard write is announced");
    beacon.check(
        matches!(
            core.clipboard_read(target, Caller::Agent),
            Err(DaemonError::HumanTakeover)
        ),
        "the clipboard belongs to the person during a takeover",
    );
    beacon.require(
        core.set_takeover(target, Caller::LocalOperator, false),
        "operator releases control",
    );
    beacon.require(
        core.clipboard_write(target, Caller::Agent, AGENT_SECRET.to_owned()),
        "agent writes again after release",
    );
    let current = beacon.require(core.session(target), "read session after clipboard traffic");
    beacon.check(
        current.state == SessionState::Connected && current.generation == session.generation,
        "clipboard traffic never disturbs the session generation",
    );

    let bytes = trajectory_bytes(&beacon, &scratch);
    for secret in [AGENT_SECRET, OPERATOR_SECRET, BLOCKED_SECRET] {
        beacon.check(
            !mentions(&bytes, secret),
            "clipboard text must occur zero times in the raw trajectory",
        );
    }
    let events = trajectory_json(&beacon, &bytes);
    let (refused, clipboard): (Vec<_>, Vec<_>) = events
        .iter()
        .filter(|event| field(event, "op").is_some_and(|op| op.starts_with("clipboard_")))
        .partition(|event| field(event, "outcome") == Some("refused"));
    beacon.check(
        refused.len() == 2
            && refused
                .iter()
                .all(|event| field(event, "caller") == Some("agent")),
        "both clipboard actions refused during the takeover are recorded as the agent's",
    );
    beacon.check(
        clipboard
            .iter()
            .filter(|event| {
                field(event, "op") == Some("clipboard_write")
                    && field(event, "outcome") == Some("completed")
            })
            .count()
            == 3,
        "every dispatched clipboard write is recorded once; rejected writes are not dispatched",
    );
    beacon.check(
        clipboard.len() == 6
            && clipboard.iter().all(|event| {
                field(event, "payloadStatus") == Some("withheld")
                    && event.get("clipboardText").is_none()
            }),
        "clipboard events record metadata and an explicit withheld status only",
    );

    // A disabled channel is reported explicitly and leaves the session healthy.
    let scratch = Scratch::new(&beacon);
    let core = daemon(&beacon, &scratch, Vec::new());
    let mut open = request(&beacon, "alice", false);
    open.clipboard = Some(false);
    let session = beacon.require(core.open_session(open), "open clipboard-disabled session");
    let target = &session.target_id;
    let read = core.clipboard_read(target, Caller::Agent);
    beacon.check(
        matches!(read, Err(DaemonError::ClipboardDisabled)),
        "disabled clipboard read fails explicitly instead of returning empty text",
    );
    let write = core.clipboard_write(target, Caller::Agent, BLOCKED_SECRET.to_owned());
    let Err(error) = write else {
        panic!(
            "[BEACON FAILED: {} / {}] disabled clipboard accepted a write",
            beacon.0, beacon.1
        );
    };
    beacon.check(
        matches!(error, DaemonError::ClipboardDisabled)
            && error.into_response().status() == StatusCode::CONFLICT,
        "disabled clipboard write maps to CLIPBOARD_DISABLED (HTTP 409)",
    );
    let healthy = beacon.require(
        core.session(target),
        "read session after disabled clipboard",
    );
    beacon.check(
        healthy.state == SessionState::Connected
            && healthy.generation == session.generation
            && healthy.disconnect_reason.is_none(),
        "a disabled clipboard channel never interrupts the session",
    );
    let frame = observation(&beacon, &core, target, session.generation, None);
    beacon.check(
        frame.png_base64.is_some(),
        "the worker keeps serving frames after clipboard refusal",
    );
    let bytes = trajectory_bytes(&beacon, &scratch);
    beacon.check(
        !mentions(&bytes, BLOCKED_SECRET),
        "refused clipboard text never reaches the trajectory",
    );
    let events = trajectory_json(&beacon, &bytes);
    for op in ["clipboard_read", "clipboard_write"] {
        beacon.check(
            events.iter().any(|event| {
                field(event, "op") == Some(op) && field(event, "outcome") == Some("disabled")
            }),
            "disabled clipboard attempts are recorded as metadata with outcome `disabled`",
        );
    }
}

#[test]
fn takeover_turns_away_only_the_agent_actions_that_collide() {
    let beacon = Beacon("viewer-live-and-replay", "agent-operator-by-default");
    let scratch = Scratch::new(&beacon);
    let core = daemon(&beacon, &scratch, Vec::new());
    let session = beacon.require(
        core.open_session(request(&beacon, "alice", false)),
        "open session",
    );
    let target = &session.target_id;
    let observe = || {
        beacon.require(
            core.observe(
                target,
                session.generation,
                Caller::Agent,
                DesktopObserveRequest::default(),
            ),
            "agent observes the desktop",
        )
    };
    let activate = || {
        core.dvc_call(
            target,
            Caller::Agent,
            DvcOp::WindowActivate {
                window_ref: "0x1".to_owned(),
            },
            None,
        )
    };
    beacon.check(
        !observe().human_takeover,
        "observations report that nobody has taken over",
    );

    beacon.require(
        core.set_takeover(target, Caller::LocalOperator, true),
        "a person takes over",
    );
    let observed = observe();
    beacon.check(
        observed.human_takeover,
        "the agent keeps seeing the desktop, and sees that a person has taken over",
    );
    beacon.check(
        matches!(
            core.send_input(target, Caller::Agent, input(&observed, click())),
            Err(DaemonError::HumanTakeover)
        ),
        "agent mouse and keyboard input is refused",
    );
    beacon.check(
        matches!(activate(), Err(DaemonError::HumanTakeover)),
        "the agent cannot move window focus",
    );
    beacon.check(
        matches!(
            core.close_session(target, Caller::Agent),
            Err(DaemonError::HumanTakeover)
        ),
        "the agent cannot close the session under the person",
    );
    let mut replace = request(&beacon, "alice", true);
    replace.direct_auth = None;
    beacon.check(
        matches!(
            core.open_session_as(replace, Caller::Agent),
            Err(DaemonError::HumanTakeover)
        ),
        "nor replace it with force",
    );
    beacon.check(
        dvc(
            &beacon,
            &core,
            target,
            Caller::Agent,
            DvcOp::TerminalCreate {
                cols: 80,
                rows: 24,
                cwd: None,
            },
            None,
        )
        .is_ok(),
        "the agent's own terminals keep working",
    );
    let own = observation(&beacon, &core, target, session.generation, None);
    beacon.check(
        core.send_input(target, Caller::LocalOperator, input(&own, click()))
            .is_ok_and(|result| result.outcome == BatchOutcome::Completed),
        "the person's input is delivered",
    );

    beacon.require(
        core.set_takeover(target, Caller::LocalOperator, false),
        "the person releases control",
    );
    beacon.check(
        core.send_input(target, Caller::Agent, input(&observe(), click()))
            .is_ok_and(|result| result.outcome == BatchOutcome::Completed),
        "the agent's input is delivered again",
    );
    beacon.check(
        !matches!(activate(), Err(DaemonError::HumanTakeover)),
        "the agent may move window focus again",
    );

    let events = trajectory_json(&beacon, &trajectory_bytes(&beacon, &scratch));
    let refused: Vec<_> = events
        .iter()
        .filter(|event| field(event, "outcome") == Some("refused"))
        .map(|event| (field(event, "caller"), field(event, "op")))
        .collect();
    beacon.check(
        refused
            == [
                (Some("agent"), Some("desktop_input")),
                (Some("agent"), Some("window_activate")),
                (Some("agent"), Some("connection_close")),
                (Some("agent"), Some("connection_close")),
            ],
        "every refusal is recorded as the agent's",
    );
    let delivered: Vec<_> = events
        .iter()
        .filter(|event| {
            field(event, "op") == Some("desktop_input")
                && field(event, "outcome") == Some("completed")
        })
        .map(|event| field(event, "caller"))
        .collect();
    beacon.check(
        delivered == [Some("local-operator"), Some("agent")],
        "the recording says who caused each input",
    );
}

#[test]
fn a_full_recording_survives_a_restart_without_credentials() {
    const PASSWORD: &str = "RDP_SIGN_IN_PASSWORD_8c11";
    const ENV_TOKEN: &str = "ENVIRONMENT_TOKEN_51fd";
    const FILE_BODY: &str = "RklMRV9CT0RZXzc3YWI=";
    const TYPED: &str = "typed for the recording";
    const COPIED: &str = "copied for the recording";
    let beacon = Beacon("trajectory-event-store", "session-event-trajectory-store");
    let scratch = Scratch::new(&beacon);
    let start = || {
        DaemonCore::new(DaemonConfig {
            recording: RecordingDetail::Full,
            ..daemon_config(&beacon, &scratch, Vec::new())
        })
    };

    let core = start();
    let mut open = request(&beacon, "alice", false);
    open.direct_auth = Some(DirectRdpAuth {
        username: "alice".to_owned(),
        password: PASSWORD.to_owned(),
        domain: None,
    });
    let session = beacon.require(core.open_session(open), "open a fully recorded session");
    let target = &session.target_id;
    beacon.check(
        session.recording == RecordingDetail::Full,
        "the session says that everything is recorded",
    );
    let observed = observation(&beacon, &core, target, session.generation, None);
    let action = InputAction::Type {
        text: TYPED.to_owned(),
    };
    beacon.require(
        core.send_input(
            target,
            Caller::LocalOperator,
            input(&observed, action.clone()),
        ),
        "type",
    );
    beacon.require(
        core.clipboard_write(target, Caller::Agent, COPIED.to_owned()),
        "copy",
    );
    let env = [("API_TOKEN".to_owned(), ENV_TOKEN.to_owned())];
    let _ = dvc(
        &beacon,
        &core,
        target,
        Caller::Agent,
        DvcOp::CommandRun {
            executable: "rdp-use-no-such-command".to_owned(),
            args: vec!["--recorded-argument".to_owned()],
            cwd: None,
            env: env.into(),
            elevation: rdp_use_protocol::dvc::ElevationMode::Limited,
            wait_ms: 50,
            timeout_ms: 1_000,
        },
        None,
    );
    let _ = dvc(
        &beacon,
        &core,
        target,
        Caller::Agent,
        DvcOp::FileWrite {
            path: scratch.0.join("guest-file").to_string_lossy().into_owned(),
            offset: 0,
            data_base64: FILE_BODY.to_owned(),
            total_size: 14,
            expected_sha256: "0".repeat(64),
            overwrite: false,
        },
        None,
    );
    drop(core);

    let core = start();
    beacon.check(
        beacon
            .require(core.sessions(), "list sessions after the restart")
            .is_empty(),
        "the restarted daemon has no session",
    );
    let recordings = beacon.require(core.recordings(), "list recordings after the restart");
    beacon.check(
        recordings.len() == 1
            && recordings[0].target_id == *target
            && recordings[0].user == "alice"
            && recordings[0].detail == RecordingDetail::Full,
        "the earlier recording is listed with its target, user, and detail",
    );
    let id = &recordings[0].recording_id;
    let events = beacon.require(core.recording_events(id), "read the earlier recording");
    let events: Vec<_> = events
        .iter()
        .map(|event| beacon.require(serde_json::to_value(event), "encode event"))
        .collect();
    let recorded = |op: &str| {
        events
            .iter()
            .find(|event| {
                field(event, "op") == Some(op) && field(event, "payloadStatus") == Some("retained")
            })
            .unwrap_or_else(|| panic!("[BEACON FAILED: {}] {op} kept no content", beacon.0))
    };
    let typed = recorded("desktop_input");
    beacon.check(
        typed["actions"] == serde_json::json!([action]),
        "typed text is kept",
    );
    let frame_ref = field(typed, "frameRef").unwrap_or_default();
    beacon.check(
        field(recorded("desktop_observe"), "frameRef") == Some(frame_ref),
        "an unchanged desktop is stored once and referenced twice",
    );
    let (recording, frame) = beacon.require(
        frame_ref.split_once('/').ok_or("no separator"),
        "split frameRef",
    );
    beacon.check(
        beacon
            .require(core.recording_frame(recording, frame), "read the frame")
            .starts_with(b"\x89PNG"),
        "the referenced screenshot is readable",
    );
    beacon.check(
        field(recorded("clipboard_write"), "clipboardText") == Some(COPIED),
        "clipboard text is kept",
    );
    let command = &recorded("command_run")["request"];
    beacon.check(
        command["args"] == serde_json::json!(["--recorded-argument"])
            && command["env"] == serde_json::json!(["API_TOKEN"]),
        "commands are kept with the names of their environment variables, not the values",
    );
    beacon.check(
        recorded("file_write")["request"]
            .get("dataBase64")
            .is_none(),
        "file contents are not kept",
    );

    let bytes = trajectory_bytes(&beacon, &scratch);
    for secret in [PASSWORD, ENV_TOKEN, FILE_BODY] {
        beacon.check(
            !mentions(&bytes, secret),
            "credentials, environment values, and file contents occur zero times",
        );
    }
    for (id, frame) in [("..", frame), (recording, "../events"), ("missing", frame)] {
        beacon.check(
            matches!(
                core.recording_frame(id, frame),
                Err(DaemonError::RecordingNotFound)
            ),
            "an ID that names no recorded frame is reported, never followed",
        );
    }

    // A daemon killed mid-write leaves an unfinished last line behind.
    let log = scratch.0.join("recordings").join(id).join("events.jsonl");
    let mut torn = beacon.require(fs::read(&log), "read the event log");
    torn.extend_from_slice(b"{\"seq\":99,\"op\":\"desk");
    beacon.require(fs::write(&log, torn), "tear the last line");
    beacon.check(
        core.recording_events(id)
            .is_ok_and(|read| read.len() == events.len()),
        "an unfinished last line does not hide the rest",
    );
}

#[test]
fn retained_commands_and_terminal_authority_over_daemon_dvc() {
    const TERMINAL_SECRET: &str = "TERMINAL_INPUT_SECRET_b41c";
    const OPERATOR_INPUT: &str = "TERMINAL_OPERATOR_SECRET_09af";
    let beacon = Beacon("guest-commands-and-terminals", "freerdp-worker-isolation");
    let scratch = Scratch::new(&beacon);
    let core = daemon(&beacon, &scratch, Vec::new());
    let session = beacon.require(
        core.open_session(request(&beacon, "alice", false)),
        "open session",
    );
    let target = &session.target_id;
    let call = |caller, op| dvc(&beacon, &core, target, caller, op, None);
    let create = |cols| DvcOp::TerminalCreate {
        cols,
        rows: 24,
        cwd: None,
    };

    let first = beacon.require(
        dvc(
            &beacon,
            &core,
            target,
            Caller::Agent,
            create(80),
            Some("term-1"),
        ),
        "create terminal",
    );
    let terminal_id = first["terminalId"].as_str().unwrap_or_default().to_owned();
    beacon.check(
        !terminal_id.is_empty() && first["epoch"] == 1 && first["holder"] == "agent",
        "a new terminal starts with an agent grant at epoch 1",
    );
    let retry = dvc(
        &beacon,
        &core,
        target,
        Caller::Agent,
        create(80),
        Some("term-1"),
    );
    beacon.check(
        matches!(&retry, Ok(result) if result["terminalId"] == terminal_id.as_str()),
        "an exact terminal_create retry recovers the original terminal",
    );
    beacon.check(
        dvc(
            &beacon,
            &core,
            target,
            Caller::Agent,
            create(100),
            Some("term-1"),
        ) == Err(DvcErrorCode::RequestIdConflict),
        "conflicting reuse of a terminal_create requestId is rejected",
    );
    let operator_terminal = beacon.require(
        dvc(
            &beacon,
            &core,
            target,
            Caller::LocalOperator,
            create(80),
            Some("term-1"),
        ),
        "same requestId from a different caller",
    );
    beacon.check(
        operator_terminal["terminalId"] != terminal_id.as_str(),
        "requestId idempotency is scoped to the caller",
    );
    let listed = beacon.require(call(Caller::Agent, DvcOp::TerminalList), "list terminals");
    beacon.check(
        listed["terminals"]
            .as_array()
            .is_some_and(|items| items.len() == 2),
        "retries and listing never create additional shells",
    );

    let forged = core.dvc_call(
        target,
        Caller::Agent,
        DvcOp::TerminalControl {
            terminal_id: terminal_id.clone(),
            holder: TerminalHolder::Human,
        },
        None,
    );
    beacon.check(
        matches!(forged, Err(DaemonError::Forbidden)),
        "an agent cannot claim a human terminal grant",
    );
    let input = |caller, epoch, data: &str| {
        call(
            caller,
            DvcOp::TerminalInput {
                terminal_id: terminal_id.clone(),
                epoch,
                data: data.to_owned(),
            },
        )
    };
    let control = |caller, holder| {
        call(
            caller,
            DvcOp::TerminalControl {
                terminal_id: terminal_id.clone(),
                holder,
            },
        )
    };
    let close = |caller, epoch| {
        call(
            caller,
            DvcOp::TerminalClose {
                terminal_id: terminal_id.clone(),
                epoch,
            },
        )
    };
    beacon.check(
        input(Caller::Agent, 1, TERMINAL_SECRET).is_ok_and(|result| result["epoch"] == 1),
        "the rejected human claim left the agent grant and epoch unchanged",
    );
    if cfg!(not(windows)) {
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut cursor = 0;
        let mut output = String::new();
        while !output.contains(TERMINAL_SECRET) {
            beacon.check(
                Instant::now() < deadline,
                "terminal_read resumes live output from the cursor within the deadline",
            );
            let chunk = beacon.require(
                call(
                    Caller::Agent,
                    DvcOp::TerminalRead {
                        terminal_id: terminal_id.clone(),
                        cursor,
                    },
                ),
                "read terminal output",
            );
            output.push_str(chunk["data"].as_str().unwrap_or_default());
            let next = chunk["cursor"].as_u64().unwrap_or(cursor);
            beacon.check(next >= cursor, "the terminal cursor never moves backwards");
            if next == cursor {
                thread::sleep(Duration::from_millis(10));
            }
            cursor = next;
        }
    }

    let takeover = beacon.require(
        control(Caller::LocalOperator, TerminalHolder::Human),
        "local operator takes the terminal",
    );
    beacon.check(
        takeover["epoch"] == 2 && takeover["holder"] == "human",
        "human takeover advances the writer epoch",
    );
    beacon.check(
        input(Caller::Agent, 1, "stale") == Err(DvcErrorCode::StaleEpoch),
        "the agent's stale epoch is fenced after takeover",
    );
    beacon.check(
        input(Caller::Agent, 2, "denied") == Err(DvcErrorCode::AuthorityDenied),
        "the agent cannot write under a human grant even with the current epoch",
    );
    beacon.check(
        call(
            Caller::Agent,
            DvcOp::TerminalResize {
                terminal_id: terminal_id.clone(),
                epoch: 2,
                cols: 120,
                rows: 40,
            },
        ) == Err(DvcErrorCode::AuthorityDenied),
        "the agent cannot resize under a human grant",
    );
    beacon.check(
        control(Caller::Agent, TerminalHolder::Agent) == Err(DvcErrorCode::AuthorityDenied),
        "an agent cannot revoke a human grant",
    );
    beacon.check(
        close(Caller::Agent, 2) == Err(DvcErrorCode::AuthorityDenied),
        "an agent cannot close a human-held terminal",
    );
    beacon.check(
        input(Caller::LocalOperator, 2, OPERATOR_INPUT).is_ok(),
        "the human writes under the current grant",
    );
    let released = beacon.require(
        control(Caller::LocalOperator, TerminalHolder::Agent),
        "local operator releases the terminal",
    );
    beacon.check(
        released["epoch"] == 3 && released["holder"] == "agent",
        "releasing the grant advances the epoch again",
    );
    beacon.check(
        input(Caller::Agent, 2, "stale") == Err(DvcErrorCode::StaleEpoch),
        "epochs from before the release stay fenced",
    );
    beacon.check(
        input(Caller::Agent, 3, "resumed").is_ok(),
        "the agent writes again under the released grant",
    );
    beacon.check(
        close(Caller::Agent, 3).is_ok_and(|result| result["closed"] == true),
        "the current writer closes the terminal",
    );
    beacon.check(
        input(Caller::Agent, 3, "late") == Err(DvcErrorCode::Conflict),
        "a closed terminal rejects input",
    );

    #[cfg(unix)]
    retained_command_lifecycle(&beacon, &core, target);

    let bytes = trajectory_bytes(&beacon, &scratch);
    for secret in [TERMINAL_SECRET, OPERATOR_INPUT, COMMAND_SECRET] {
        beacon.check(
            !mentions(&bytes, secret),
            "terminal and command payloads must occur zero times in the raw trajectory",
        );
    }
    let events = trajectory_json(&beacon, &bytes);
    let companion: Vec<_> = events
        .iter()
        .filter(|event| {
            field(event, "op")
                .is_some_and(|op| op.starts_with("terminal_") || op.starts_with("command_"))
        })
        .collect();
    beacon.check(
        !companion.is_empty()
            && companion
                .iter()
                .all(|event| field(event, "payloadStatus") == Some("withheld")),
        "companion operations record metadata with an explicit withheld status",
    );
    beacon.check(
        companion.iter().all(|event| {
            field(event, "caller")
                .is_some_and(|caller| ["local-operator", "agent"].contains(&caller))
        }),
        "the trusted caller identity is recorded for every companion operation",
    );
    beacon.check(
        companion
            .iter()
            .any(|event| field(event, "caller") == Some("local-operator"))
            && companion
                .iter()
                .any(|event| field(event, "caller") == Some("agent")),
        "both trusted caller identities are attributed",
    );
}

const COMMAND_SECRET: &str = "COMMAND_STDIN_SECRET_e92d";

#[cfg(unix)]
fn retained_command_lifecycle(beacon: &Beacon, core: &DaemonCore, target: &CanonicalTarget) {
    use rdp_use_protocol::dvc::ElevationMode;

    let call = |op, request_id| dvc(beacon, core, target, Caller::Agent, op, request_id);
    let run = || DvcOp::CommandRun {
        executable: "cat".to_owned(),
        args: Vec::new(),
        cwd: None,
        env: Default::default(),
        elevation: ElevationMode::Limited,
        wait_ms: 50,
        timeout_ms: 10_000,
    };
    let started = beacon.require(call(run(), Some("run-1")), "start a retained command");
    let run_id = started["runId"].as_str().unwrap_or_default().to_owned();
    beacon.check(
        !run_id.is_empty() && started["running"] == true,
        "reaching waitMs returns a retained run without cancelling the process",
    );
    let retry = call(run(), Some("run-1"));
    beacon.check(
        matches!(&retry, Ok(result) if result["runId"] == run_id.as_str()),
        "an exact command_run retry recovers the original run instead of starting another",
    );
    let line = format!("{COMMAND_SECRET}\n");
    let accepted = beacon.require(
        call(
            DvcOp::CommandStdin {
                run_id: run_id.clone(),
                data: line.clone(),
                eof: false,
            },
            Some("stdin-1"),
        ),
        "send stdin to the retained command",
    );
    beacon.check(
        accepted["bytesAccepted"] == line.len(),
        "command_stdin accepts every byte",
    );
    let read = |cursor| {
        call(
            DvcOp::CommandRead {
                run_id: run_id.clone(),
                cursor,
            },
            None,
        )
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    let echoed = loop {
        let snapshot = beacon.require(read(0), "read retained command output");
        if snapshot["stdout"] == line.as_str() {
            break snapshot;
        }
        beacon.check(
            Instant::now() < deadline,
            "retained command output must arrive within the deadline",
        );
        thread::sleep(Duration::from_millis(10));
    };
    let cursor = echoed["cursor"].as_u64().unwrap_or_default();
    beacon.check(
        cursor == line.len() as u64 && echoed["gap"] == false,
        "the output cursor advances by exactly the retained bytes",
    );
    let resumed = beacon.require(read(cursor), "resume output after the cursor");
    beacon.check(
        resumed["stdout"] == "" && resumed["running"] == true,
        "command_read resumes strictly after the supplied cursor",
    );
    let cancelled = beacon.require(
        call(
            DvcOp::CommandCancel {
                run_id: run_id.clone(),
            },
            None,
        ),
        "cancel the retained command",
    );
    beacon.check(
        cancelled["running"] == false && cancelled["cleanup"] == "observed",
        "command_cancel reports observed cleanup once the exit is observed",
    );
    beacon.check(
        read(cursor).is_ok_and(|snapshot| snapshot["running"] == false),
        "the retained run reports the observed exit after cancellation",
    );
    beacon.check(
        call(
            DvcOp::CommandStdin {
                run_id: run_id.clone(),
                data: "late".to_owned(),
                eof: true,
            },
            Some("stdin-2"),
        ) == Err(DvcErrorCode::Conflict),
        "stdin to an exited command is rejected",
    );
    beacon.check(
        call(
            DvcOp::CommandRead {
                run_id: "run-unknown".to_owned(),
                cursor: 0,
            },
            None,
        ) == Err(DvcErrorCode::NotFound),
        "unknown runs are reported explicitly",
    );
}
