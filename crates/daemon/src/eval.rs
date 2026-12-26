//! Evaluation runner (`evaluation-guest-readback`).
//!
//! Named, repeatable scenarios execute only through the public `/api/v1` HTTP
//! surface via [`DaemonClient`], exactly as production callers do. Every pass is
//! established by an independent guest readback (file, command, clipboard,
//! terminal, or desktop state), never by a delivery acknowledgement alone. Run
//! summaries carry normalized trajectory events so runs compare at event
//! granularity with [`diff_runs`].

use std::{
    collections::BTreeMap,
    fmt::Write as _,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use rdp_use_protocol::{
    CanonicalTarget,
    dvc::{DVC_CHANNEL_CONTROL, DVC_CHANNEL_MAINTENANCE},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::mcp::DaemonClient;

pub const EVAL_SCHEMA_VERSION: u32 = 1;

const POLL_INTERVAL: Duration = Duration::from_millis(100);
/// A cold PowerShell can take several seconds to start.
const POLL_ATTEMPTS: u32 = 150;

// Independent guest readback primitives an assertion may rest on.
const READBACK_CLIPBOARD: &str = "clipboard_read";
const READBACK_FILE_READ: &str = "file_read";
const READBACK_FILE_LIST: &str = "file_list";
const READBACK_COMMAND: &str = "command_read";
const READBACK_TERMINAL_READ: &str = "terminal_read";
const READBACK_TERMINAL_LIST: &str = "terminal_list";
const READBACK_OBSERVE: &str = "desktop_observe";
const READBACK_TRAJECTORY: &str = "trajectory_read";
/// Marks a failure that never reached a readback (transport error, aborted step).
const READBACK_NONE: &str = "none";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvalRunSummary {
    pub schema_version: u32,
    pub scenario: String,
    pub target_id: String,
    pub started_at_ms: u64,
    pub duration_ms: u64,
    pub passed: bool,
    pub assertions: Vec<EvalAssertion>,
    pub events: Vec<EvalEventRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvalAssertion {
    pub name: String,
    pub passed: bool,
    pub readback_kind: String,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvalEventRecord {
    pub seq: u64,
    pub op: String,
    pub outcome: String,
    pub duration_ms: u64,
    pub payload_status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvalDiff {
    pub scenario: String,
    pub baseline_passed: bool,
    pub candidate_passed: bool,
    pub regressions: Vec<String>,
    pub fixes: Vec<String>,
    pub duration_delta_ms: i64,
    pub baseline_event_count: usize,
    pub candidate_event_count: usize,
    pub event_diffs: Vec<EventDiffEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventDiffEntry {
    pub index: usize,
    pub kind: EventDiffKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub baseline: Option<EventKey>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub candidate: Option<EventKey>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventDiffKind {
    /// Both runs have an event at `index` with a different
    /// `(op, outcome, payload_status)`.
    Changed,
    /// Only the candidate has an event at `index`.
    Added,
    /// Only the baseline has an event at `index`.
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventKey {
    pub op: String,
    pub outcome: String,
    pub payload_status: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ScenarioInfo {
    pub name: &'static str,
    pub description: &'static str,
}

#[derive(Debug, Clone, Default)]
pub struct EvalOptions {
    /// Absolute guest scratch directory for `file-roundtrip`; defaults to
    /// `C:\Windows\Temp` on Windows guests and `/tmp` otherwise.
    pub guest_scratch_dir: Option<String>,
    /// Opens the session as this user through `POST /sessions/open` before the
    /// scenario and closes it afterwards.
    pub open_user: Option<String>,
}

#[derive(Debug, Clone, Copy)]
enum Scenario {
    ClipboardRoundtrip,
    FileRoundtrip,
    TerminalControlReadback,
    CommandRetainedReadback,
    DesktopObserveDelta,
}

impl Scenario {
    const ALL: [Self; 5] = [
        Self::ClipboardRoundtrip,
        Self::FileRoundtrip,
        Self::TerminalControlReadback,
        Self::CommandRetainedReadback,
        Self::DesktopObserveDelta,
    ];

    fn info(self) -> ScenarioInfo {
        let (name, description) = match self {
            Self::ClipboardRoundtrip => (
                "clipboard-roundtrip",
                "Writes a synthetic marker to the guest clipboard, reads it back (and independently through Get-Clipboard on Windows guests), and verifies the trajectory keeps the marker only in a full recording.",
            ),
            Self::FileRoundtrip => (
                "file-roundtrip",
                "Publishes a synthetic guest file with a SHA-256 guard and verifies it through file_read content/digest and file_list.",
            ),
            Self::TerminalControlReadback => (
                "terminal-control-readback",
                "Creates an idempotent terminal, takes a fresh writer grant, confirms the agent cannot claim a person's grant, writes a probe, reads it back, closes it, and confirms closure via terminal_list.",
            ),
            Self::CommandRetainedReadback => (
                "command-retained-readback",
                "Runs a bounded explicit guest command and verifies exit status and marker output through command_read.",
            ),
            Self::DesktopObserveDelta => (
                "desktop-observe-delta",
                "Captures a baseline observation and a delta since it, verifies stable geometry and that desktop_observe events carry a frame only in a full recording.",
            ),
        };
        ScenarioInfo { name, description }
    }

    fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.info().name == name)
    }
}

pub fn list_scenarios() -> Vec<ScenarioInfo> {
    Scenario::ALL.into_iter().map(Scenario::info).collect()
}

/// Runs one named scenario against `target` over the public daemon HTTP API.
///
/// Step failures become failed assertions so the summary stays comparable;
/// `Err` is reserved for an unknown scenario or a session that cannot be
/// opened or inspected. A failed `--open` close becomes a failed
/// `session_close` assertion, or is appended to the primary error.
pub async fn run_scenario(
    client: &DaemonClient,
    scenario: &str,
    target: &CanonicalTarget,
    options: &EvalOptions,
) -> Result<EvalRunSummary, String> {
    let kind =
        Scenario::from_name(scenario).ok_or_else(|| format!("unknown scenario '{scenario}'"))?;
    let path = format!(
        "/sessions/{}",
        percent_encoding::utf8_percent_encode(target.as_str(), percent_encoding::NON_ALPHANUMERIC)
    );
    if let Some(user) = &options.open_user {
        client
            .post_json(
                "/sessions/open",
                &json!({ "targetId": target, "user": user }),
            )
            .await?;
    }
    let summary = execute(client, kind, target, path.clone(), options).await;
    if options.open_user.is_none() {
        return summary;
    }
    let Err(close_err) = client.post_json(&format!("{path}/close"), &json!({})).await else {
        return summary;
    };
    match summary {
        Ok(mut summary) => {
            push_assertion(
                &mut summary.assertions,
                "session_close",
                READBACK_NONE,
                false,
                close_err,
            );
            summary.passed = false;
            Ok(summary)
        }
        Err(primary) => Err(format!(
            "{primary} (session close also failed: {close_err})"
        )),
    }
}

async fn execute(
    client: &DaemonClient,
    scenario: Scenario,
    target: &CanonicalTarget,
    path: String,
    options: &EvalOptions,
) -> Result<EvalRunSummary, String> {
    let started_at_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
    let clock = Instant::now();
    let mut run = Run {
        client,
        target,
        path,
        anchor: None,
        assertions: Vec::new(),
    };
    let existing = run.trajectory().await?;
    run.anchor = existing
        .last()
        .map(|last| {
            event_id(last)
                .map(|id| TrajectoryAnchor {
                    index: existing.len() - 1,
                    id,
                })
                .ok_or("trajectory event has no generation/seq identity")
        })
        .transpose()?;

    let outcome = match scenario {
        Scenario::ClipboardRoundtrip => clipboard_roundtrip(&mut run).await,
        Scenario::FileRoundtrip => file_roundtrip(&mut run, options).await,
        Scenario::TerminalControlReadback => terminal_control_readback(&mut run).await,
        Scenario::CommandRetainedReadback => command_retained_readback(&mut run).await,
        Scenario::DesktopObserveDelta => desktop_observe_delta(&mut run).await,
    };
    if let Err(error) = outcome {
        run.check("scenario_completed", READBACK_NONE, false, error);
    }
    let events = match run.trajectory().await {
        Ok(all) => {
            let (events, continuity) = run.since_anchor(all);
            let (continuous, detail) = match continuity {
                Ok(()) => (
                    true,
                    format!("{} events after the scenario anchor", events.len()),
                ),
                Err(error) => (false, error),
            };
            run.check(
                "trajectory_continuity",
                READBACK_TRAJECTORY,
                continuous,
                detail,
            );
            events.iter().map(event_record).collect()
        }
        Err(error) => {
            run.check("trajectory_collected", READBACK_TRAJECTORY, false, error);
            Vec::new()
        }
    };
    let passed = !run.assertions.is_empty() && run.assertions.iter().all(|a| a.passed);
    Ok(EvalRunSummary {
        schema_version: EVAL_SCHEMA_VERSION,
        scenario: scenario.info().name.to_owned(),
        target_id: target.to_string(),
        started_at_ms,
        duration_ms: u64::try_from(clock.elapsed().as_millis()).unwrap_or(u64::MAX),
        passed,
        assertions: run.assertions,
        events,
    })
}

/// Deterministic, side-effect-free comparison of two run summaries.
///
/// Both summaries must share the current schema version and scenario and
/// carry unique, non-empty assertion names. A regression is an assertion that
/// passed in the baseline and did not pass in the candidate (failed or never
/// reached), or a candidate-only assertion that failed; a green-to-red run with
/// no such assertion regresses as `run_passed`. A fix is an assertion that
/// failed in the baseline and passed in the candidate. Events are compared
/// positionally by `(op, outcome, payload_status)`.
pub fn diff_runs(
    baseline: &EvalRunSummary,
    candidate: &EvalRunSummary,
) -> Result<EvalDiff, String> {
    for (label, run) in [("baseline", baseline), ("candidate", candidate)] {
        if run.schema_version != EVAL_SCHEMA_VERSION {
            return Err(format!(
                "{label} has unsupported eval schema version {}",
                run.schema_version
            ));
        }
    }
    if baseline.scenario != candidate.scenario {
        return Err(format!(
            "cannot diff scenario '{}' against '{}'",
            baseline.scenario, candidate.scenario
        ));
    }
    let before = assertion_outcomes("baseline", baseline)?;
    let after = assertion_outcomes("candidate", candidate)?;

    let mut regressions: Vec<String> = baseline
        .assertions
        .iter()
        .filter(|a| a.passed && after.get(a.name.as_str()) != Some(&true))
        .chain(
            candidate
                .assertions
                .iter()
                .filter(|a| !a.passed && !before.contains_key(a.name.as_str())),
        )
        .map(|a| a.name.clone())
        .collect();
    if baseline.passed && !candidate.passed && regressions.is_empty() {
        regressions.push("run_passed".to_owned());
    }
    let fixes = baseline
        .assertions
        .iter()
        .filter(|a| !a.passed && after.get(a.name.as_str()) == Some(&true))
        .map(|a| a.name.clone())
        .collect();

    let key = |event: &EvalEventRecord| EventKey {
        op: event.op.clone(),
        outcome: event.outcome.clone(),
        payload_status: event.payload_status.clone(),
    };
    let mut event_diffs = Vec::new();
    for index in 0..baseline.events.len().max(candidate.events.len()) {
        let (before, after) = (baseline.events.get(index), candidate.events.get(index));
        let kind = match (before, after) {
            (Some(b), Some(c))
                if b.op == c.op
                    && b.outcome == c.outcome
                    && b.payload_status == c.payload_status =>
            {
                continue;
            }
            (Some(_), Some(_)) => EventDiffKind::Changed,
            (Some(_), None) => EventDiffKind::Removed,
            (None, _) => EventDiffKind::Added,
        };
        event_diffs.push(EventDiffEntry {
            index,
            kind,
            baseline: before.map(key),
            candidate: after.map(key),
        });
    }

    Ok(EvalDiff {
        scenario: baseline.scenario.clone(),
        baseline_passed: baseline.passed,
        candidate_passed: candidate.passed,
        regressions,
        fixes,
        duration_delta_ms: i64::try_from(candidate.duration_ms)
            .unwrap_or(i64::MAX)
            .saturating_sub(i64::try_from(baseline.duration_ms).unwrap_or(i64::MAX)),
        baseline_event_count: baseline.events.len(),
        candidate_event_count: candidate.events.len(),
        event_diffs,
    })
}

/// Assertion name -> passed, rejecting empty or duplicate names.
fn assertion_outcomes<'a>(
    label: &str,
    run: &'a EvalRunSummary,
) -> Result<BTreeMap<&'a str, bool>, String> {
    let mut outcomes = BTreeMap::new();
    for assertion in &run.assertions {
        if assertion.name.is_empty() {
            return Err(format!("{label} has an assertion without a name"));
        }
        if outcomes
            .insert(assertion.name.as_str(), assertion.passed)
            .is_some()
        {
            return Err(format!(
                "{label} has duplicate assertion '{}'",
                assertion.name
            ));
        }
    }
    Ok(outcomes)
}

/// Records an assertion; a repeated name folds into the existing entry (failing
/// it if either failed) so a summary never carries duplicate names.
fn push_assertion(
    assertions: &mut Vec<EvalAssertion>,
    name: &str,
    readback_kind: &str,
    passed: bool,
    detail: String,
) {
    if let Some(existing) = assertions.iter_mut().find(|a| a.name == name) {
        existing.passed &= passed;
        existing.detail.push_str("; ");
        existing.detail.push_str(&detail);
        return;
    }
    assertions.push(EvalAssertion {
        name: name.to_owned(),
        passed,
        readback_kind: readback_kind.to_owned(),
        detail,
    });
}

/// `(generation, seq)` identity of a trajectory event.
fn event_id(event: &Value) -> Option<(u64, u64)> {
    Some((event["generation"].as_u64()?, event["seq"].as_u64()?))
}

/// The last trajectory event before the scenario started.
#[derive(Clone, Copy)]
struct TrajectoryAnchor {
    index: usize,
    id: (u64, u64),
}

struct Run<'a> {
    client: &'a DaemonClient,
    target: &'a CanonicalTarget,
    /// `/sessions/<encoded target>`.
    path: String,
    /// Events after this anchor belong to this run; `None` when the trajectory
    /// was empty at the start.
    anchor: Option<TrajectoryAnchor>,
    assertions: Vec<EvalAssertion>,
}

impl Run<'_> {
    fn check(&mut self, name: &str, readback_kind: &str, passed: bool, detail: String) {
        push_assertion(&mut self.assertions, name, readback_kind, passed, detail);
    }

    /// `POST /sessions/:target/dvc`; returns the companion `result` or its error.
    async fn dvc(
        &self,
        channel: &str,
        op: Value,
        request_id: Option<&str>,
    ) -> Result<Value, String> {
        let op_type = op["type"].as_str().unwrap_or_default().to_owned();
        let mut body = json!({ "channel": channel, "op": op });
        if let Some(id) = request_id {
            body["requestId"] = json!(id);
        }
        let mut response = self
            .client
            .post_json(&format!("{}/dvc", self.path), &body)
            .await?;
        if response["status"] == "ok" {
            return Ok(response["result"].take());
        }
        Err(format!(
            "{op_type} failed: {}: {}",
            response["code"].as_str().unwrap_or("unknown"),
            response["message"].as_str().unwrap_or_default()
        ))
    }

    async fn control(&self, op: Value) -> Result<Value, String> {
        self.dvc(DVC_CHANNEL_CONTROL, op, None).await
    }

    async fn guest_info(&self) -> Result<Value, String> {
        self.dvc(
            DVC_CHANNEL_MAINTENANCE,
            json!({ "type": "guest_info" }),
            None,
        )
        .await
    }

    async fn guest_is_windows(&self) -> Result<bool, String> {
        Ok(self.guest_info().await?["os"] == "windows")
    }

    /// Whether the daemon keeps everything for this session, or metadata only.
    async fn is_full_recording(&self) -> Result<bool, String> {
        let body = self.client.get_json("/sessions").await?;
        let session = body["sessions"]
            .as_array()
            .and_then(|sessions| {
                sessions
                    .iter()
                    .find(|s| s["targetId"] == self.target.as_str())
            })
            .ok_or("the session is not listed")?;
        Ok(session["recording"] == "full")
    }

    async fn trajectory(&self) -> Result<Vec<Value>, String> {
        let mut body = self
            .client
            .get_json(&format!("{}/trajectory", self.path))
            .await?;
        match body["events"].take() {
            Value::Array(events) => Ok(events),
            _ => Err("trajectory response has no events array".to_owned()),
        }
    }

    /// Splits off the events recorded after the anchor. If the anchor is no
    /// longer at its recorded position, keeps every event ordered after it by
    /// `(generation, seq)` and reports the discontinuity.
    fn since_anchor(&self, mut events: Vec<Value>) -> (Vec<Value>, Result<(), String>) {
        let Some(anchor) = self.anchor else {
            return (events, Ok(()));
        };
        if events.get(anchor.index).and_then(event_id) == Some(anchor.id) {
            return (events.split_off(anchor.index + 1), Ok(()));
        }
        events.retain(|e| event_id(e).is_some_and(|id| id > anchor.id));
        let (generation, seq) = anchor.id;
        let error = format!(
            "trajectory anchor generation {generation} seq {seq} is no longer at index {}",
            anchor.index
        );
        (events, Err(error))
    }

    /// Trajectory events recorded since the scenario started; fails when the
    /// trajectory lost continuity with the scenario anchor.
    async fn events(&self) -> Result<Vec<Value>, String> {
        let (events, continuity) = self.since_anchor(self.trajectory().await?);
        continuity.map(|()| events)
    }
}

fn event_record(event: &Value) -> EvalEventRecord {
    let text = |key: &str| event[key].as_str().unwrap_or_default().to_owned();
    EvalEventRecord {
        seq: event["seq"].as_u64().unwrap_or_default(),
        op: text("op"),
        outcome: text("outcome"),
        duration_ms: event["durationMs"].as_u64().unwrap_or_default(),
        payload_status: text("payloadStatus"),
    }
}

fn unique_marker(prefix: &str) -> String {
    format!("rdp-use-eval-{prefix}-{}", Uuid::new_v4().simple())
}

/// Clipboard text as the guest itself reports it (PowerShell `Get-Clipboard`).
const WINDOWS_CLIPBOARD_READ: [&str; 4] = [
    "-NoProfile",
    "-NonInteractive",
    "-Command",
    "Get-Clipboard -Raw",
];

async fn clipboard_roundtrip(run: &mut Run<'_>) -> Result<(), String> {
    let windows = run.guest_is_windows().await?;
    let marker = unique_marker("clip");
    run.client
        .post_json(
            &format!("{}/clipboard", run.path),
            &json!({ "text": marker }),
        )
        .await?;
    let read = run
        .client
        .get_json(&format!("{}/clipboard", run.path))
        .await?;
    let text = read["text"].as_str().unwrap_or_default();
    run.check(
        "clipboard_readback_matches",
        READBACK_CLIPBOARD,
        text == marker,
        format!("read {} bytes (cached: {})", text.len(), read["cached"]),
    );
    // `clipboard_read` may serve a cached copy; on a Windows guest the guest's
    // own clipboard must independently hold the exact marker.
    if windows {
        let guest = run_command(
            run,
            "powershell.exe",
            WINDOWS_CLIPBOARD_READ.map(str::to_owned).to_vec(),
        )
        .await?;
        let stdout = guest["stdout"].as_str().unwrap_or_default();
        run.check(
            "clipboard_guest_readback_matches",
            READBACK_COMMAND,
            guest["exitCode"] == 0 && stdout.trim_end_matches(['\r', '\n']) == marker,
            format!(
                "Get-Clipboard exitCode {}, read {} stdout bytes",
                guest["exitCode"],
                stdout.len()
            ),
        );
    }

    let full = run.is_full_recording().await?;
    let events = run.events().await?;
    let raw = serde_json::to_string(&events).map_err(|e| e.to_string())?;
    run.check(
        "clipboard_marker_recorded_only_in_full",
        READBACK_TRAJECTORY,
        raw.contains(&marker) == full,
        format!(
            "scanned {} trajectory events, full recording: {full}",
            events.len()
        ),
    );
    let recorded = |op: &str| events.iter().any(|e| e["op"] == op);
    run.check(
        "clipboard_events_recorded",
        READBACK_TRAJECTORY,
        recorded("clipboard_write") && recorded("clipboard_read"),
        "clipboard_write and clipboard_read events present".to_owned(),
    );
    Ok(())
}

async fn file_roundtrip(run: &mut Run<'_>, options: &EvalOptions) -> Result<(), String> {
    let windows = run.guest_is_windows().await?;
    let separator = if windows { '\\' } else { '/' };
    let scratch = match &options.guest_scratch_dir {
        Some(dir) => dir.clone(),
        None if windows => r"C:\Windows\Temp".to_owned(),
        None => "/tmp".to_owned(),
    };
    // A unique directory keeps the file_list readback independent of how
    // crowded the scratch directory is.
    let dir = format!(
        "{}{separator}{}",
        scratch.trim_end_matches(['/', '\\']),
        unique_marker("file")
    );
    let file_name = "probe.txt";
    let file_path = format!("{dir}{separator}{file_name}");
    let content = format!("{}\n", unique_marker("content"));
    let sha256 = Sha256::digest(content.as_bytes()).iter().fold(
        String::with_capacity(64),
        |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        },
    );

    let written = run
        .control(json!({
            "type": "file_write",
            "path": file_path,
            "offset": 0,
            "dataBase64": STANDARD.encode(content.as_bytes()),
            "totalSize": content.len(),
            "expectedSha256": sha256,
            "overwrite": false,
        }))
        .await?;
    if written["published"] != true {
        return Err(format!("file_write did not publish: {written}"));
    }

    let read = run
        .control(json!({
            "type": "file_read",
            "path": file_path,
            "offset": 0,
            "maxBytes": 64 * 1024,
            "encoding": "utf8",
        }))
        .await?;
    run.check(
        "file_content_matches",
        READBACK_FILE_READ,
        read["data"].as_str() == Some(content.as_str()) && read["eof"] == true,
        format!("read {} of {} bytes", read["bytesRead"], content.len()),
    );
    let digest = read["sha256"].as_str().unwrap_or_default();
    run.check(
        "file_sha256_matches",
        READBACK_FILE_READ,
        digest.eq_ignore_ascii_case(&sha256),
        format!("expected {sha256}, guest reported {digest}"),
    );

    let listing = run
        .control(json!({ "type": "file_list", "path": dir, "limit": 16 }))
        .await?;
    let listed = listing["entries"].as_array().is_some_and(|entries| {
        entries
            .iter()
            .any(|e| e["name"] == file_name && e["isDir"] == false && e["size"] == content.len())
    });
    run.check(
        "file_listed",
        READBACK_FILE_LIST,
        listed,
        format!("{file_name} with {} bytes in {dir}", content.len()),
    );
    Ok(())
}

async fn terminal_control_readback(run: &mut Run<'_>) -> Result<(), String> {
    let request_id = format!("eval-terminal-{}", Uuid::new_v4().simple());
    let create = json!({ "type": "terminal_create", "cols": 120, "rows": 30 });
    let first = run
        .dvc(DVC_CHANNEL_CONTROL, create.clone(), Some(&request_id))
        .await?;
    let terminal_id = first["terminalId"]
        .as_str()
        .ok_or("terminal_create returned no terminalId")?
        .to_owned();
    let mut epoch = first["epoch"].as_u64().unwrap_or(1);

    let primary = terminal_steps(run, create, &request_id, &terminal_id, &mut epoch).await;

    // Always close the terminal, even when a step above failed.
    let reader: &Run<'_> = run;
    let cleanup = async {
        reader
            .control(json!({ "type": "terminal_close", "terminalId": terminal_id, "epoch": epoch }))
            .await?;
        terminal_entries(reader, &terminal_id).await
    }
    .await;
    match cleanup {
        Ok(listed) => run.check(
            "terminal_closed",
            READBACK_TERMINAL_LIST,
            listed.first().is_some_and(|t| t["closed"] == true),
            format!("listed {}", listed.first().unwrap_or(&Value::Null)),
        ),
        Err(error) => run.check("terminal_cleanup", READBACK_NONE, false, error),
    }
    primary
}

/// Idempotent retry, writer grant, and probe readback for an open terminal;
/// advances `epoch` with every writer grant so cleanup can close it.
async fn terminal_steps(
    run: &mut Run<'_>,
    create: Value,
    request_id: &str,
    terminal_id: &str,
    epoch: &mut u64,
) -> Result<(), String> {
    let retry = run
        .dvc(DVC_CHANNEL_CONTROL, create, Some(request_id))
        .await?;
    let listed = terminal_entries(run, terminal_id).await?;
    run.check(
        "terminal_create_idempotent",
        READBACK_TERMINAL_LIST,
        retry["terminalId"] == terminal_id && listed.len() == 1,
        format!(
            "retry returned {}, listed {} time(s)",
            retry["terminalId"],
            listed.len()
        ),
    );

    let grant = |holder: &str| json!({ "type": "terminal_control", "terminalId": terminal_id, "holder": holder });
    let control = run.control(grant("agent")).await?;
    *epoch = control["epoch"].as_u64().unwrap_or(*epoch);
    let claimed = run.control(grant("human")).await;
    let listed = terminal_entries(run, terminal_id).await?;
    run.check(
        "terminal_agent_grant",
        READBACK_TERMINAL_LIST,
        *epoch == 2
            && claimed.is_err()
            && listed
                .first()
                .is_some_and(|t| t["holder"] == "agent" && t["epoch"] == 2),
        format!(
            "control epoch {}, claim as a person refused: {}, listed {}",
            control["epoch"],
            claimed.is_err(),
            listed.first().unwrap_or(&Value::Null)
        ),
    );

    let probe = unique_marker("term");
    run.control(json!({
        "type": "terminal_input",
        "terminalId": terminal_id,
        "epoch": *epoch,
        // Run it: a shell may color or split the echo of what is typed, but not output.
        "data": format!("echo {probe}\r"),
    }))
    .await?;
    let mut output = String::new();
    let mut cursor = 0;
    for _ in 0..POLL_ATTEMPTS {
        let read = run
            .control(
                json!({ "type": "terminal_read", "terminalId": terminal_id, "cursor": cursor }),
            )
            .await?;
        output.push_str(read["data"].as_str().unwrap_or_default());
        cursor = read["cursor"].as_u64().unwrap_or(cursor);
        if output.contains(&probe) || read["closed"] == true {
            break;
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
    run.check(
        "terminal_probe_readback",
        READBACK_TERMINAL_READ,
        output.contains(&probe),
        format!("read {} output bytes", output.len()),
    );
    Ok(())
}

/// `terminal_list` entries carrying `terminal_id`.
async fn terminal_entries(run: &Run<'_>, terminal_id: &str) -> Result<Vec<Value>, String> {
    let mut list = run.control(json!({ "type": "terminal_list" })).await?;
    let Value::Array(terminals) = list["terminals"].take() else {
        return Err("terminal_list returned no terminals array".to_owned());
    };
    Ok(terminals
        .into_iter()
        .filter(|t| t["terminalId"] == terminal_id)
        .collect())
}

async fn command_retained_readback(run: &mut Run<'_>) -> Result<(), String> {
    let marker = unique_marker("cmd");
    let (executable, args) = if run.guest_is_windows().await? {
        (
            "cmd.exe",
            vec!["/c".to_owned(), "echo".to_owned(), marker.clone()],
        )
    } else {
        (
            "/bin/sh",
            vec!["-c".to_owned(), format!("printf '%s' {marker}")],
        )
    };
    let read = run_command(run, executable, args).await?;
    run.check(
        "command_exit_zero",
        READBACK_COMMAND,
        read["running"] == false && read["exitCode"] == 0,
        format!("running {}, exitCode {}", read["running"], read["exitCode"]),
    );
    run.check(
        "command_output_complete",
        READBACK_COMMAND,
        read["outputComplete"] == true,
        format!("outputComplete {}", read["outputComplete"]),
    );
    let stdout = read["stdout"].as_str().unwrap_or_default();
    run.check(
        "command_marker_output",
        READBACK_COMMAND,
        stdout.contains(&marker),
        format!("read {} stdout bytes", stdout.len()),
    );
    Ok(())
}

/// Runs `executable` on the guest and polls `command_read` until it exits with
/// complete output (or the poll budget runs out); returns the last read.
///
/// Scenarios need a command to run, not a particular privilege, so this asks for
/// the one the companion has: it refuses the other.
async fn run_command(run: &Run<'_>, executable: &str, args: Vec<String>) -> Result<Value, String> {
    let elevation = if run.guest_info().await?["elevation"] == "elevated" {
        "elevated"
    } else {
        "limited"
    };
    let started = run
        .control(json!({
            "type": "command_run",
            "executable": executable,
            "args": args,
            "elevation": elevation,
            "waitMs": 5_000,
            "timeoutMs": 30_000,
        }))
        .await?;
    let run_id = started["runId"]
        .as_str()
        .ok_or("command_run returned no runId")?
        .to_owned();

    let mut read = Value::Null;
    for _ in 0..POLL_ATTEMPTS {
        read = run
            .control(json!({ "type": "command_read", "runId": run_id, "cursor": 0 }))
            .await?;
        if read["running"] == false && read["outputComplete"] == true {
            break;
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
    Ok(read)
}

const OBSERVE_OUTCOMES: [&str; 3] = ["captured", "unchanged", "baseline_reset"];

async fn desktop_observe_delta(run: &mut Run<'_>) -> Result<(), String> {
    let observe = format!("{}/observe", run.path);
    let baseline = run.client.post_json(&observe, &json!({})).await?;
    let baseline_id = baseline["observationId"]
        .as_str()
        .ok_or("desktop_observe returned no observationId")?;
    let delta = run
        .client
        .post_json(&observe, &json!({ "since": baseline_id }))
        .await?;

    // Concrete `(generation, width, height)`; `None` unless all are valid.
    let geometry = |v: &Value| {
        let generation = v["generation"].as_u64().filter(|g| *g >= 1)?;
        let width = v["width"].as_u64().filter(|w| *w > 0)?;
        let height = v["height"].as_u64().filter(|h| *h > 0)?;
        Some((generation, width, height))
    };
    let baseline_geometry = geometry(&baseline);
    let delta_geometry = geometry(&delta);
    run.check(
        "observe_baseline_captured",
        READBACK_OBSERVE,
        baseline_geometry.is_some()
            && baseline["pngBase64"]
                .as_str()
                .is_some_and(|png| !png.is_empty()),
        format!(
            "generation {}, {}x{}, png {} bytes",
            baseline["generation"],
            baseline["width"],
            baseline["height"],
            baseline["pngBase64"].as_str().map_or(0, str::len)
        ),
    );
    run.check(
        "observe_delta_unchanged",
        READBACK_OBSERVE,
        delta["unchanged"] == true
            && delta["baselineReset"] == false
            && delta.get("pngBase64").is_none(),
        format!(
            "unchanged {}, baselineReset {}, png present {}",
            delta["unchanged"],
            delta["baselineReset"],
            delta.get("pngBase64").is_some()
        ),
    );
    run.check(
        "observe_geometry_consistent",
        READBACK_OBSERVE,
        baseline_geometry.is_some() && baseline_geometry == delta_geometry,
        format!(
            "baseline {}x{} gen {}, delta {}x{} gen {}",
            baseline["width"],
            baseline["height"],
            baseline["generation"],
            delta["width"],
            delta["height"],
            delta["generation"]
        ),
    );

    let full = run.is_full_recording().await?;
    let events = run.events().await?;
    let observed: Vec<&Value> = events
        .iter()
        .filter(|e| e["op"] == "desktop_observe")
        .collect();
    let recorded = |e: &Value| {
        e["outcome"]
            .as_str()
            .is_some_and(|o| OBSERVE_OUTCOMES.contains(&o))
            && e["frameRef"].is_string() == full
    };
    run.check(
        "observe_frames_recorded_only_in_full",
        READBACK_TRAJECTORY,
        observed.len() >= 2 && observed.iter().all(|e| recorded(e)),
        format!(
            "full recording: {full}, {} desktop_observe events, statuses {:?}",
            observed.len(),
            observed
                .iter()
                .map(|e| e["payloadStatus"].as_str().unwrap_or("missing"))
                .collect::<Vec<_>>()
        ),
    );
    Ok(())
}
