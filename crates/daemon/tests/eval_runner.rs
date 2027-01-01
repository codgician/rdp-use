use std::{collections::BTreeSet, fs, path::PathBuf, process::Command, sync::Arc};

use rdp_use_daemon::{
    DaemonConfig, DaemonCore,
    eval::{
        EVAL_SCHEMA_VERSION, EvalAssertion, EvalEventRecord, EvalOptions, EvalRunSummary,
        EventDiffKind, EventKey, diff_runs, list_scenarios, run_scenario,
    },
    mcp::DaemonClient,
    server::{AgentAccess, ServerConfig, serve},
};
use rdp_use_protocol::CanonicalTarget;
use tokio::net::TcpListener;
use uuid::Uuid;

const SCENARIOS: [&str; 5] = [
    "clipboard-roundtrip",
    "file-roundtrip",
    "terminal-control-readback",
    "command-retained-readback",
    "desktop-observe-delta",
];

const READBACK_KINDS: [&str; 8] = [
    "clipboard_read",
    "file_read",
    "file_list",
    "command_read",
    "terminal_read",
    "terminal_list",
    "desktop_observe",
    "trajectory_read",
];

fn mock_worker_bin() -> PathBuf {
    if let Some(path) = std::env::var_os("RDP_USE_WORKER_BIN") {
        return PathBuf::from(path);
    }
    let name = format!("rdp-worker{}", std::env::consts::EXE_SUFFIX);
    let current = std::env::current_exe().expect("test exe path");
    current
        .ancestors()
        .skip(1)
        .map(|dir| dir.join(&name))
        .find(|candidate| candidate.is_file())
        .unwrap_or_else(|| {
            current
                .parent()
                .and_then(|p| p.parent())
                .expect("target debug dir")
                .join(&name)
        })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn evaluation_runner_executes_all_scenarios_over_production_http_and_diffs_runs() {
    let scratch = std::env::temp_dir().join(format!("rdp-use-eval-beacon-{}", Uuid::new_v4()));
    let guest_scratch = scratch.join("guest");
    fs::create_dir_all(&guest_scratch).expect("create guest scratch dir");
    let credentials = scratch.join("credentials.json");
    let mut file = fs::OpenOptions::new();
    file.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        file.mode(0o600);
    }
    serde_json::to_writer(
        file.open(&credentials).expect("create credentials file"),
        &serde_json::json!([{
            "targetId": "direct-rdp://127.0.0.1:3389", "user": "eval-operator", "password": "test-password"
        }]),
    )
    .expect("write credentials file");

    let mut config = DaemonConfig {
        recording_dir: scratch.join("recordings"),
        rdp_credentials_file: Some(credentials),
        auto_reconnect: false,
        ..DaemonConfig::default()
    };
    config.worker.binary = mock_worker_bin();
    config.worker.args = vec!["--backend".into(), "mock".into()];

    let core = Arc::new(DaemonCore::new(config));
    let token = format!("eval-beacon-{}", Uuid::new_v4().simple());
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local addr");
    let server = tokio::spawn(serve(
        listener,
        Arc::clone(&core),
        ServerConfig {
            token: None,
            agent: Some(AgentAccess {
                token: token.clone(),
                targets: None,
            }),
            viewer_dir: None,
        },
    ));

    let client = DaemonClient::new(format!("http://{addr}"), token).expect("daemon client");
    let target: CanonicalTarget = "direct-rdp://127.0.0.1:3389".parse().expect("target");
    let scenarios = list_scenarios();
    assert_eq!(
        scenarios.iter().map(|s| s.name).collect::<BTreeSet<_>>(),
        BTreeSet::from(SCENARIOS),
    );
    assert_eq!(
        scenarios.len(),
        SCENARIOS.len(),
        "scenario names are unique"
    );

    let options = EvalOptions {
        guest_scratch_dir: Some(guest_scratch.to_string_lossy().into_owned()),
        open_user: Some("eval-operator".to_owned()),
    };

    let mut baseline_file = None;
    for info in &scenarios {
        let summary = run_scenario(&client, info.name, &target, &options)
            .await
            .unwrap_or_else(|e| panic!("scenario '{}' errored: {e}", info.name));
        assert_eq!(summary.schema_version, EVAL_SCHEMA_VERSION);
        assert_eq!(summary.scenario, info.name);
        let names: BTreeSet<_> = summary.assertions.iter().map(|a| &a.name).collect();
        assert_eq!(
            names.len(),
            summary.assertions.len(),
            "scenario '{}' emitted duplicate assertion names",
            info.name
        );
        assert!(
            summary
                .assertions
                .iter()
                .any(|a| a.name == "trajectory_continuity" && a.passed),
            "scenario '{}' lost trajectory continuity: {:?}",
            info.name,
            summary.assertions
        );
        assert!(
            summary
                .assertions
                .iter()
                .filter(|a| a.passed)
                .all(|a| READBACK_KINDS.contains(&a.readback_kind.as_str())),
            "every passing assertion must cite an independent readback primitive: {:?}",
            summary.assertions
        );
        // On a Windows host the mock's companion "guest" is the host itself,
        // whose real clipboard the mock RDP clipboard never reaches; the
        // independent guest readback must refuse to trust the cached copy.
        if cfg!(windows) && info.name == "clipboard-roundtrip" {
            let failed: Vec<_> = summary.assertions.iter().filter(|a| !a.passed).collect();
            assert!(!summary.passed);
            assert_eq!(
                failed.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(),
                ["clipboard_guest_readback_matches"],
                "{:?}",
                summary.assertions
            );
            assert_eq!(failed[0].readback_kind, "command_read");
            continue;
        }
        assert!(
            summary.passed,
            "scenario '{}' failed: {:?}",
            info.name, summary.assertions
        );
        if info.name == "clipboard-roundtrip" {
            assert!(
                summary
                    .assertions
                    .iter()
                    .any(|a| a.name == "clipboard_readback_matches"
                        && a.readback_kind == "clipboard_read"
                        && a.detail.contains("cached: true")),
                "mock clipboard readback must report its cached provenance: {:?}",
                summary.assertions
            );
        }
        if info.name == "file-roundtrip" {
            baseline_file = Some(summary);
        }
    }

    // Re-run file-roundtrip: the cross-run diff reports no regressions and
    // identical events.
    let baseline = baseline_file.expect("file-roundtrip baseline");
    let candidate = run_scenario(&client, "file-roundtrip", &target, &options)
        .await
        .expect("candidate run");
    let clean_diff = diff_runs(&baseline, &candidate).expect("comparable runs");
    assert!(clean_diff.baseline_passed && clean_diff.candidate_passed);
    assert!(clean_diff.regressions.is_empty());
    assert!(clean_diff.fixes.is_empty());
    assert!(
        clean_diff.event_diffs.is_empty(),
        "{:?}",
        clean_diff.event_diffs
    );

    // Flipping one candidate assertion is caught as exactly that regression.
    let mut regressed = candidate.clone();
    regressed.passed = false;
    regressed.assertions[0].passed = false;
    let reg_diff = diff_runs(&baseline, &regressed).expect("comparable runs");
    assert!(!reg_diff.candidate_passed);
    assert_eq!(
        reg_diff.regressions,
        vec![baseline.assertions[0].name.clone()]
    );

    assert!(
        run_scenario(&client, "no-such-scenario", &target, &options)
            .await
            .is_err()
    );

    server.abort();
    let _ = fs::remove_dir_all(&scratch);
}

fn summary(
    scenario: &str,
    assertions: &[(&str, bool)],
    events: &[(&str, &str, &str)],
) -> EvalRunSummary {
    EvalRunSummary {
        schema_version: EVAL_SCHEMA_VERSION,
        scenario: scenario.to_owned(),
        target_id: "direct-rdp://127.0.0.1:3389".to_owned(),
        started_at_ms: 0,
        duration_ms: 10,
        passed: !assertions.is_empty() && assertions.iter().all(|(_, passed)| *passed),
        assertions: assertions
            .iter()
            .map(|&(name, passed)| EvalAssertion {
                name: name.to_owned(),
                passed,
                readback_kind: "file_read".to_owned(),
                detail: String::new(),
            })
            .collect(),
        events: events
            .iter()
            .zip(1..)
            .map(|(&(op, outcome, payload_status), seq)| EvalEventRecord {
                seq,
                op: op.to_owned(),
                outcome: outcome.to_owned(),
                duration_ms: 1,
                payload_status: payload_status.to_owned(),
            })
            .collect(),
    }
}

fn key(op: &str, outcome: &str, payload_status: &str) -> EventKey {
    EventKey {
        op: op.to_owned(),
        outcome: outcome.to_owned(),
        payload_status: payload_status.to_owned(),
    }
}

const OBSERVE: (&str, &str, &str) = ("desktop_observe", "captured", "withheld");
const READ: (&str, &str, &str) = ("file_read", "ok", "metadata_only");

type AssertionPair<'a> = (&'a str, bool);
type AssertionCase<'a> = (
    &'a str,
    &'a [AssertionPair<'a>],
    &'a [AssertionPair<'a>],
    &'a [&'a str],
    &'a [&'a str],
);
type EventTuple<'a> = (&'a str, &'a str, &'a str);
type EventCase<'a> = (
    &'a str,
    &'a [EventTuple<'a>],
    &'a [EventTuple<'a>],
    Vec<(usize, EventDiffKind)>,
);

#[test]
fn diff_runs_classifies_assertions_across_runs() {
    let green = [("file_content_matches", true), ("file_listed", true)];
    let cases: [AssertionCase<'_>; 6] = [
        ("identical", &green, &green, &[], &[]),
        (
            "passing assertion fails",
            &green,
            &[("file_content_matches", true), ("file_listed", false)],
            &["file_listed"],
            &[],
        ),
        (
            "passing assertion missing",
            &green,
            &[("file_content_matches", true)],
            &["file_listed"],
            &[],
        ),
        (
            "new assertion fails",
            &green,
            &[
                ("file_content_matches", true),
                ("file_listed", true),
                ("trajectory_collected", false),
            ],
            &["trajectory_collected"],
            &[],
        ),
        (
            "failing assertion fixed",
            &[("file_content_matches", true), ("file_listed", false)],
            &green,
            &[],
            &["file_listed"],
        ),
        (
            "failing assertion stays failing",
            &[("file_content_matches", true), ("file_listed", false)],
            &[("file_content_matches", true), ("file_listed", false)],
            &[],
            &[],
        ),
    ];
    for (case, before, after, regressions, fixes) in cases {
        let diff = diff_runs(
            &summary("file-roundtrip", before, &[]),
            &summary("file-roundtrip", after, &[]),
        )
        .unwrap_or_else(|e| panic!("{case}: {e}"));
        assert_eq!(diff.regressions, regressions, "{case}: regressions");
        assert_eq!(diff.fixes, fixes, "{case}: fixes");
    }
}

#[test]
fn diff_runs_flags_green_to_red_run_without_assertion_regression() {
    let baseline = summary("file-roundtrip", &[("file_listed", true)], &[]);
    let mut candidate = baseline.clone();
    candidate.passed = false;
    let diff = diff_runs(&baseline, &candidate).expect("comparable runs");
    assert_eq!(diff.regressions, ["run_passed"]);
}

#[test]
fn diff_runs_reports_changed_added_and_removed_events() {
    let changed_status = ("desktop_observe", "captured", "retained");
    let cases: [EventCase<'_>; 5] = [
        ("identical", &[OBSERVE, READ], &[OBSERVE, READ], vec![]),
        (
            "payload retained",
            &[OBSERVE],
            &[changed_status],
            vec![(0, EventDiffKind::Changed)],
        ),
        (
            "outcome changed",
            &[OBSERVE],
            &[("desktop_observe", "unchanged", "withheld")],
            vec![(0, EventDiffKind::Changed)],
        ),
        (
            "event added",
            &[OBSERVE],
            &[OBSERVE, READ],
            vec![(1, EventDiffKind::Added)],
        ),
        (
            "event removed",
            &[OBSERVE, READ],
            &[OBSERVE],
            vec![(1, EventDiffKind::Removed)],
        ),
    ];
    for (case, before, after, expected) in cases {
        let diff = diff_runs(
            &summary("desktop-observe-delta", &[("observe", true)], before),
            &summary("desktop-observe-delta", &[("observe", true)], after),
        )
        .unwrap_or_else(|e| panic!("{case}: {e}"));
        assert_eq!(
            diff.event_diffs
                .iter()
                .map(|e| (e.index, e.kind))
                .collect::<Vec<_>>(),
            expected,
            "{case}"
        );
        assert_eq!(diff.baseline_event_count, before.len(), "{case}");
        assert_eq!(diff.candidate_event_count, after.len(), "{case}");
    }

    let retained = diff_runs(
        &summary("desktop-observe-delta", &[("observe", true)], &[OBSERVE]),
        &summary(
            "desktop-observe-delta",
            &[("observe", true)],
            &[changed_status],
        ),
    )
    .expect("comparable runs");
    let entry = &retained.event_diffs[0];
    assert_eq!(
        entry.baseline,
        Some(key("desktop_observe", "captured", "withheld"))
    );
    assert_eq!(
        entry.candidate,
        Some(key("desktop_observe", "captured", "retained"))
    );

    let added = diff_runs(
        &summary("desktop-observe-delta", &[("observe", true)], &[]),
        &summary("desktop-observe-delta", &[("observe", true)], &[READ]),
    )
    .expect("comparable runs");
    assert_eq!(added.event_diffs[0].baseline, None);
    assert_eq!(
        added.event_diffs[0].candidate,
        Some(key("file_read", "ok", "metadata_only"))
    );
}

#[test]
fn diff_runs_rejects_incomparable_summaries() {
    let valid = summary("file-roundtrip", &[("file_listed", true)], &[]);
    let duplicate = summary(
        "file-roundtrip",
        &[("file_listed", true), ("file_listed", false)],
        &[],
    );
    let unnamed = summary("file-roundtrip", &[("", true)], &[]);
    let other_scenario = summary("clipboard-roundtrip", &[("file_listed", true)], &[]);
    let mut future_schema = valid.clone();
    future_schema.schema_version = EVAL_SCHEMA_VERSION + 1;

    let cases = [
        ("duplicate in baseline", &duplicate, &valid),
        ("duplicate in candidate", &valid, &duplicate),
        ("missing name in baseline", &unnamed, &valid),
        ("missing name in candidate", &valid, &unnamed),
        ("scenario mismatch", &valid, &other_scenario),
        ("unsupported schema", &valid, &future_schema),
    ];
    for (case, baseline, candidate) in cases {
        assert!(
            diff_runs(baseline, candidate).is_err(),
            "{case} must be rejected"
        );
    }
}

#[test]
fn eval_cli_exit_codes_follow_diff_and_baseline_validation() {
    let dir = std::env::temp_dir().join(format!("rdp-use-eval-cli-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).expect("create temp dir");
    let write = |name: &str, summary: &EvalRunSummary| {
        let path = dir.join(name);
        fs::write(&path, serde_json::to_vec(summary).expect("serialize")).expect("write");
        path
    };
    let green = summary("file-roundtrip", &[("file_listed", true)], &[READ]);
    let baseline = write("baseline.json", &green);
    let clean = write("clean.json", &green);
    let regressed = write(
        "regressed.json",
        &summary("file-roundtrip", &[("file_listed", false)], &[READ]),
    );
    let other = write(
        "other.json",
        &summary("clipboard-roundtrip", &[("file_listed", true)], &[READ]),
    );
    let cli = || Command::new(env!("CARGO_BIN_EXE_rdp-use"));
    let diff = |candidate: &PathBuf| {
        cli()
            .arg("eval")
            .arg("diff")
            .arg(&baseline)
            .arg(candidate)
            .output()
            .expect("run rdp-use eval diff")
    };

    let clean_out = diff(&clean);
    assert!(clean_out.status.success(), "{clean_out:?}");
    let report: serde_json::Value = serde_json::from_slice(&clean_out.stdout).expect("diff json");
    assert_eq!(report["regressions"], serde_json::json!([]));

    let regressed_out = diff(&regressed);
    assert!(!regressed_out.status.success(), "{regressed_out:?}");
    let report: serde_json::Value =
        serde_json::from_slice(&regressed_out.stdout).expect("diff json");
    assert_eq!(report["regressions"], serde_json::json!(["file_listed"]));

    let mismatch_out = diff(&other);
    assert!(!mismatch_out.status.success(), "{mismatch_out:?}");
    assert!(mismatch_out.stdout.is_empty());

    // A baseline for another scenario is refused before any daemon contact.
    let run_out = cli()
        .args(["eval", "run", "--scenario", "clipboard-roundtrip"])
        .args(["--target", "direct-rdp://127.0.0.1:3389", "--baseline"])
        .arg(&baseline)
        .args(["--daemon-url", "http://127.0.0.1:9", "--no-autostart"])
        .arg("--state-dir")
        .arg(dir.join("state"))
        .output()
        .expect("run rdp-use eval run");
    assert!(!run_out.status.success(), "{run_out:?}");
    assert!(
        String::from_utf8_lossy(&run_out.stderr)
            .contains("baseline is for scenario 'file-roundtrip', not 'clipboard-roundtrip'"),
        "{run_out:?}"
    );

    let _ = fs::remove_dir_all(&dir);
}
