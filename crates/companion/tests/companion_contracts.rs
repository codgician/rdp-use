use std::fs;

use base64::{Engine, engine::general_purpose::STANDARD};
use rdp_use_companion::{
    CompanionCore,
    terminals::{LOCAL_OPERATOR_CALLER, TerminalQueryFilter, strip_terminal_queries},
    update::{UpdateConfig, activate_update},
};
use rdp_use_protocol::dvc::{
    DVC_PROTOCOL_VERSION, DvcErrorCode, DvcOp, DvcPayload, DvcRequest, FileEncoding, TerminalHolder,
};
use sha2::{Digest, Sha256};
use uuid::Uuid;

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn req(epoch: u64, request_id: &str, op: DvcOp) -> DvcRequest {
    req_as("agent:test", epoch, request_id, op)
}

fn req_as(caller: &str, epoch: u64, request_id: &str, op: DvcOp) -> DvcRequest {
    DvcRequest {
        version: DVC_PROTOCOL_VERSION,
        channel_epoch: epoch,
        request_id: request_id.into(),
        caller: caller.into(),
        op,
    }
}

fn error_code(payload: &DvcPayload) -> Option<DvcErrorCode> {
    match payload {
        DvcPayload::Error { code, .. } => Some(*code),
        DvcPayload::Ok { .. } => None,
    }
}

fn ok_result(payload: DvcPayload) -> serde_json::Value {
    match payload {
        DvcPayload::Ok { result } => result,
        DvcPayload::Error { code, message } => panic!("expected Ok, got {code:?}: {message}"),
    }
}

fn create_terminal(core: &mut CompanionCore, request_id: &str) -> String {
    let res = ok_result(
        core.handle(req(
            1,
            request_id,
            DvcOp::TerminalCreate {
                cols: 80,
                rows: 24,
                cwd: None,
            },
        ))
        .payload,
    );
    res["terminalId"].as_str().unwrap().to_owned()
}

fn control(
    core: &mut CompanionCore,
    caller: &str,
    request_id: &str,
    terminal_id: &str,
    holder: TerminalHolder,
) -> DvcPayload {
    core.handle(req_as(
        caller,
        1,
        request_id,
        DvcOp::TerminalControl {
            terminal_id: terminal_id.to_owned(),
            holder,
        },
    ))
    .payload
}

fn input(
    core: &mut CompanionCore,
    caller: &str,
    request_id: &str,
    terminal_id: &str,
    epoch: u64,
    data: &str,
) -> DvcPayload {
    core.handle(req_as(
        caller,
        1,
        request_id,
        DvcOp::TerminalInput {
            terminal_id: terminal_id.to_owned(),
            epoch,
            data: data.into(),
        },
    ))
    .payload
}

#[test]
fn channel_epoch_fencing_rejects_stale_epoch_requests() {
    let mut core = CompanionCore::new(2, None);
    let resp = core.handle(req(1, "r1", DvcOp::Ping));
    assert!(matches!(
        resp.payload,
        DvcPayload::Error {
            code: DvcErrorCode::StaleEpoch,
            ..
        }
    ));
}

#[test]
fn independent_channel_epochs_do_not_invalidate_sibling_channels() {
    use rdp_use_protocol::dvc::{DVC_CHANNEL_CONTROL, DVC_CHANNEL_MAINTENANCE, DVC_CHANNEL_TUNNEL};

    let mut core = CompanionCore::new(1, None);
    core.set_channel_epoch_for(DVC_CHANNEL_MAINTENANCE, 3);
    // Maintenance channel rejects epoch 1 and accepts epoch 3.
    let stale_maint = core.handle_on(DVC_CHANNEL_MAINTENANCE, req(1, "m-stale", DvcOp::Ping));
    assert!(matches!(
        stale_maint.payload,
        DvcPayload::Error {
            code: DvcErrorCode::StaleEpoch,
            ..
        }
    ));
    let ok_maint = core.handle_on(DVC_CHANNEL_MAINTENANCE, req(3, "m-ok", DvcOp::Ping));
    assert!(matches!(ok_maint.payload, DvcPayload::Ok { .. }));
    // Control and Tunnel channels remain at epoch 1.
    let ok_ctrl = core.handle_on(DVC_CHANNEL_CONTROL, req(1, "c-ok", DvcOp::TerminalList));
    assert!(matches!(ok_ctrl.payload, DvcPayload::Ok { .. }));
    assert_eq!(core.channel_epoch_for(DVC_CHANNEL_TUNNEL), 1);
}

#[test]
fn terminal_idempotency_and_human_authority_fencing() {
    let mut core = CompanionCore::new(1, None);
    let create = req(
        1,
        "term-req-1",
        DvcOp::TerminalCreate {
            cols: 120,
            rows: 36,
            cwd: None,
        },
    );
    let first = core.handle(create.clone());
    let DvcPayload::Ok { result: first_res } = first.payload else {
        panic!("expected Ok");
    };
    let term_id = first_res["terminalId"].as_str().unwrap().to_owned();

    // Exact retry returns identical terminalId without creating a second shell.
    let retry = core.handle(create);
    let DvcPayload::Ok { result: retry_res } = retry.payload else {
        panic!("expected Ok replay");
    };
    assert_eq!(retry_res["terminalId"], term_id);

    // Conflicting reuse of requestId is rejected.
    let conflict = core.handle(req(
        1,
        "term-req-1",
        DvcOp::TerminalCreate {
            cols: 80,
            rows: 24,
            cwd: None,
        },
    ));
    assert!(matches!(
        conflict.payload,
        DvcPayload::Error {
            code: DvcErrorCode::RequestIdConflict,
            ..
        }
    ));

    // Human (local operator) takes over from Agent -> epoch advances to 2.
    let human = core.handle(req_as(
        LOCAL_OPERATOR_CALLER,
        1,
        "ctrl-1",
        DvcOp::TerminalControl {
            terminal_id: term_id.clone(),
            holder: TerminalHolder::Human,
        },
    ));
    let DvcPayload::Ok { result: human_res } = human.payload else {
        panic!("expected Ok human takeover");
    };
    assert_eq!(human_res["epoch"], 2);

    // Stale writer epoch (1) is rejected.
    let stale_in = core.handle(req(
        1,
        "in-1",
        DvcOp::TerminalInput {
            terminal_id: term_id.clone(),
            epoch: 1,
            data: "whoami\r".into(),
        },
    ));
    assert!(matches!(
        stale_in.payload,
        DvcPayload::Error {
            code: DvcErrorCode::StaleEpoch,
            ..
        }
    ));

    // Agent CANNOT revoke Human's grant.
    let revoke = core.handle(req(
        1,
        "ctrl-2",
        DvcOp::TerminalControl {
            terminal_id: term_id,
            holder: TerminalHolder::Agent,
        },
    ));
    assert!(matches!(
        revoke.payload,
        DvcPayload::Error {
            code: DvcErrorCode::AuthorityDenied,
            ..
        }
    ));
}

#[test]
fn agent_cannot_claim_or_revoke_human_terminal_grant() {
    let mut core = CompanionCore::new(1, None);
    let term = create_terminal(&mut core, "create");

    // Agent cannot claim Human, and the denied attempt does not advance the epoch.
    let claim = control(&mut core, "agent", "a-claim", &term, TerminalHolder::Human);
    assert_eq!(error_code(&claim), Some(DvcErrorCode::AuthorityDenied));
    let echoed = input(&mut core, "agent", "a-in-1", &term, 1, "dir\r");
    assert!(
        error_code(&echoed).is_none(),
        "agent still writes at epoch 1"
    );

    // Human takes over; agent can neither revoke nor write under the human grant.
    let take = ok_result(control(
        &mut core,
        LOCAL_OPERATOR_CALLER,
        "h-take",
        &term,
        TerminalHolder::Human,
    ));
    assert_eq!(take["epoch"], 2);
    let revoke = control(&mut core, "agent", "a-revoke", &term, TerminalHolder::Agent);
    assert_eq!(error_code(&revoke), Some(DvcErrorCode::AuthorityDenied));
    let write = input(&mut core, "agent", "a-in-2", &term, 2, "x");
    assert_eq!(error_code(&write), Some(DvcErrorCode::AuthorityDenied));
    let close = core.handle(req_as(
        "agent",
        1,
        "a-close",
        DvcOp::TerminalClose {
            terminal_id: term.clone(),
            epoch: 2,
        },
    ));
    assert_eq!(
        error_code(&close.payload),
        Some(DvcErrorCode::AuthorityDenied)
    );
}

#[test]
fn local_operator_takes_over_and_releases_terminal_with_epoch_fencing() {
    let mut core = CompanionCore::new(1, None);
    let term = create_terminal(&mut core, "create");

    let take = ok_result(control(
        &mut core,
        LOCAL_OPERATOR_CALLER,
        "h-take",
        &term,
        TerminalHolder::Human,
    ));
    assert_eq!(take["holder"], "human");
    assert_eq!(take["epoch"], 2);
    let stale = input(&mut core, LOCAL_OPERATOR_CALLER, "h-stale", &term, 1, "x");
    assert_eq!(error_code(&stale), Some(DvcErrorCode::StaleEpoch));
    let typed = input(
        &mut core,
        LOCAL_OPERATOR_CALLER,
        "h-in",
        &term,
        2,
        "echo hi\r",
    );
    assert!(error_code(&typed).is_none());

    // Human releases back to the agent; epoch advances again.
    let release = ok_result(control(
        &mut core,
        LOCAL_OPERATOR_CALLER,
        "h-release",
        &term,
        TerminalHolder::Agent,
    ));
    assert_eq!(release["holder"], "agent");
    assert_eq!(release["epoch"], 3);
    let stale_human = input(&mut core, LOCAL_OPERATOR_CALLER, "h-stale-2", &term, 2, "x");
    assert_eq!(error_code(&stale_human), Some(DvcErrorCode::StaleEpoch));
    let agent_in = input(&mut core, "agent", "a-in", &term, 3, "ver\r");
    assert!(error_code(&agent_in).is_none());
}

#[cfg(not(windows))]
#[test]
fn mock_terminal_input_round_trips_through_terminal_read_without_queries() {
    let mut core = CompanionCore::new(1, None);
    let term = create_terminal(&mut core, "create");
    let written = input(
        &mut core,
        "agent",
        "in",
        &term,
        1,
        "\u{1b}[31mred\u{1b}[0m\u{1b}[6n ok",
    );
    assert!(error_code(&written).is_none());
    let read = ok_result(
        core.handle(req(
            1,
            "read",
            DvcOp::TerminalRead {
                terminal_id: term,
                cursor: 0,
            },
        ))
        .payload,
    );
    assert_eq!(read["data"], "\u{1b}[31mred\u{1b}[0m ok");
    assert_eq!(read["gap"], false);
}

#[cfg(not(windows))]
#[test]
fn mock_terminal_ring_strips_query_split_across_writes_with_exact_cursors() {
    let mut core = CompanionCore::new(1, None);
    let term = create_terminal(&mut core, "create");
    let read_at = |core: &mut CompanionCore, id: &str, cursor: u64| {
        ok_result(
            core.handle(req(
                1,
                id,
                DvcOp::TerminalRead {
                    terminal_id: term.clone(),
                    cursor,
                },
            ))
            .payload,
        )
    };
    assert!(error_code(&input(&mut core, "agent", "a", &term, 1, "ab\u{1b}[6")).is_none());
    let first = read_at(&mut core, "r1", 0);
    assert_eq!(first["data"], "ab");
    assert_eq!(first["cursor"], 2);
    assert!(error_code(&input(&mut core, "agent", "b", &term, 1, "ncd")).is_none());
    let second = read_at(&mut core, "r2", 2);
    assert_eq!(second["data"], "cd");
    assert_eq!(second["cursor"], 4);
    assert_eq!(second["gap"], false);
    assert_eq!(read_at(&mut core, "r3", 0)["data"], "abcd");
}

#[test]
fn terminal_query_filter_strips_split_csi_query_without_leakage() {
    let mut filter = TerminalQueryFilter::default();
    let mut out = filter.push("\u{1b}[6");
    out.push_str(&filter.push("n"));
    out.push_str(&filter.finish());
    assert_eq!(out, "");

    // Split OSC color query and split ST terminator are stripped whole.
    let mut filter = TerminalQueryFilter::default();
    let mut out = filter.push("x\u{1b}]1");
    out.push_str(&filter.push("1;?\u{1b}"));
    out.push_str(&filter.push("\\y"));
    out.push_str(&filter.finish());
    assert_eq!(out, "xy");

    // Split non-query sequences pass through intact once complete.
    let mut filter = TerminalQueryFilter::default();
    let mut out = filter.push("\u{1b}[3");
    out.push_str(&filter.push("1mred"));
    assert_eq!(out, "\u{1b}[31mred");
}

#[test]
fn terminal_query_filter_releases_unterminated_escape_beyond_bound() {
    let mut filter = TerminalQueryFilter::default();
    let long = format!("\u{1b}]8;;{}", "a".repeat(400));
    assert_eq!(filter.push(&long), long);
    assert_eq!(filter.finish(), "");
}

#[test]
fn strip_terminal_queries_keeps_osc_titles_and_strips_only_query_capable_osc_codes() {
    assert_eq!(
        strip_terminal_queries("\u{1b}]0;Build ready?\u{7}"),
        "\u{1b}]0;Build ready?\u{7}"
    );
    assert_eq!(
        strip_terminal_queries("\u{1b}]2;?\u{1b}\\"),
        "\u{1b}]2;?\u{1b}\\"
    );
    assert_eq!(strip_terminal_queries("\u{1b}]10;?\u{7}"), "");
    assert_eq!(strip_terminal_queries("\u{1b}]4;1;?\u{7}"), "");
    assert_eq!(strip_terminal_queries("\u{1b}]52;c;?\u{7}"), "");
    assert_eq!(strip_terminal_queries("\u{1b}]52;;?\u{7}"), "");
    assert_eq!(
        strip_terminal_queries("\u{1b}]52;c;aGk=\u{7}"),
        "\u{1b}]52;c;aGk=\u{7}"
    );
}

#[test]
fn strip_terminal_queries_removes_queries_and_preserves_colors_and_text() {
    let input = concat!(
        "\u{1b}[1;32mPS C:\\>\u{1b}[0m ",
        "\u{1b}[6n\u{1b}[5n\u{1b}[c\u{1b}[>c",
        "\u{1b}]10;?\u{7}\u{1b}]11;?\u{1b}\\",
        "\u{1b}]0;title\u{7}héllo\u{1b}[2J\u{1b}[H",
    );
    assert_eq!(
        strip_terminal_queries(input),
        "\u{1b}[1;32mPS C:\\>\u{1b}[0m \u{1b}]0;title\u{7}héllo\u{1b}[2J\u{1b}[H"
    );
    // Incomplete trailing sequences pass through unchanged.
    assert_eq!(strip_terminal_queries("abc\u{1b}[6"), "abc\u{1b}[6");
}

#[test]
fn file_write_enforces_sha256_overwrite_and_resumable_chunks_and_file_read_returns_whole_sha256() {
    let dir = std::env::temp_dir().join(format!("rdp-use-comp-file-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let target = dir.join("payload.txt");
    let target_str = target.to_string_lossy().into_owned();
    let full = b"hello world from rdp-use companion!";
    let digest = sha256_hex(full);

    let mut core = CompanionCore::new(1, None);

    // Chunk 1 (not yet published)
    let c1 = core.handle(req(
        1,
        "fw-1",
        DvcOp::FileWrite {
            path: target_str.clone(),
            offset: 0,
            data_base64: STANDARD.encode(&full[..12]),
            total_size: full.len() as u64,
            expected_sha256: digest.clone(),
            overwrite: false,
        },
    ));
    let DvcPayload::Ok { result: r1 } = c1.payload else {
        panic!("expected Ok chunk 1");
    };
    assert_eq!(r1["published"], false);
    assert_eq!(r1["durableOffset"], 12);
    assert!(!target.exists());

    // Chunk 2 (completes & publishes atomically)
    let c2 = core.handle(req(
        1,
        "fw-2",
        DvcOp::FileWrite {
            path: target_str.clone(),
            offset: 12,
            data_base64: STANDARD.encode(&full[12..]),
            total_size: full.len() as u64,
            expected_sha256: digest.clone(),
            overwrite: false,
        },
    ));
    let DvcPayload::Ok { result: r2 } = c2.payload else {
        panic!("expected Ok chunk 2");
    };
    assert_eq!(r2["published"], true);
    assert_eq!(fs::read(&target).unwrap(), full);

    // Overwrite without overwrite: true is refused.
    let no_overwrite = core.handle(req(
        1,
        "fw-3",
        DvcOp::FileWrite {
            path: target_str.clone(),
            offset: 0,
            data_base64: STANDARD.encode(b"new"),
            total_size: 3,
            expected_sha256: sha256_hex(b"new"),
            overwrite: false,
        },
    ));
    assert!(matches!(
        no_overwrite.payload,
        DvcPayload::Error {
            code: DvcErrorCode::OverwriteRequired,
            ..
        }
    ));

    // Bad SHA-256 is rejected and leaves existing file intact.
    let bad_sha = core.handle(req(
        1,
        "fw-4",
        DvcOp::FileWrite {
            path: target_str.clone(),
            offset: 0,
            data_base64: STANDARD.encode(b"bad"),
            total_size: 3,
            expected_sha256: "0".repeat(64),
            overwrite: true,
        },
    ));
    assert!(matches!(
        bad_sha.payload,
        DvcPayload::Error {
            code: DvcErrorCode::DigestMismatch,
            ..
        }
    ));
    assert_eq!(fs::read(&target).unwrap(), full);

    // file_read returns whole-file SHA-256 at EOF.
    let read_tail = core.handle(req(
        1,
        "fr-1",
        DvcOp::FileRead {
            path: target_str,
            offset: 12,
            max_bytes: 1024,
            encoding: FileEncoding::Utf8,
        },
    ));
    let DvcPayload::Ok { result: rr } = read_tail.payload else {
        panic!("expected Ok file_read");
    };
    assert_eq!(rr["eof"], true);
    assert_eq!(rr["sha256"], digest);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn update_activate_rejects_busy_bad_digest_and_rolls_back_on_failed_handoff() {
    let dir = std::env::temp_dir().join(format!("rdp-use-comp-upd-{}", Uuid::new_v4()));
    let release_dir = dir.join("release");
    let install_dir = dir.join("install");
    fs::create_dir_all(&release_dir).unwrap();
    fs::create_dir_all(&install_dir).unwrap();

    let old_bytes = b"companion-v1";
    let new_bytes = b"companion-v2-verified";
    let release_artifact = release_dir.join("rdp-use-companion.exe");
    fs::write(&release_artifact, new_bytes).unwrap();
    fs::write(install_dir.join("rdp-use-companion.exe"), old_bytes).unwrap();

    let cfg = UpdateConfig {
        release_artifact,
        install_dir: install_dir.clone(),
        active_binary_name: "rdp-use-companion.exe".into(),
    };
    let good_sha = sha256_hex(new_bytes);

    // Busy rejects activation.
    let busy = activate_update(&cfg, &good_sha, new_bytes.len() as u64, true, false);
    assert!(matches!(
        busy,
        DvcPayload::Error {
            code: DvcErrorCode::Busy,
            ..
        }
    ));

    // Bad digest rejects activation and leaves v1 intact.
    let bad = activate_update(&cfg, &"f".repeat(64), new_bytes.len() as u64, false, false);
    assert!(matches!(
        bad,
        DvcPayload::Error {
            code: DvcErrorCode::DigestMismatch,
            ..
        }
    ));
    assert_eq!(
        fs::read(install_dir.join("rdp-use-companion.exe")).unwrap(),
        old_bytes
    );

    // Failed handoff automatically restores v1!
    let failed_handoff = activate_update(&cfg, &good_sha, new_bytes.len() as u64, false, true);
    assert!(matches!(
        failed_handoff,
        DvcPayload::Error {
            code: DvcErrorCode::Internal,
            ..
        }
    ));
    assert_eq!(
        fs::read(install_dir.join("rdp-use-companion.exe")).unwrap(),
        old_bytes
    );

    // Clean activation succeeds and installs v2.
    let ok = activate_update(&cfg, &good_sha, new_bytes.len() as u64, false, false);
    assert!(matches!(ok, DvcPayload::Ok { .. }));
    assert_eq!(
        fs::read(install_dir.join("rdp-use-companion.exe")).unwrap(),
        new_bytes
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn tunnel_loopback_tcp_exchange_and_epoch_teardown() {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        thread,
        time::Duration,
    };

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let echo = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buf = [0u8; 64];
        if let Ok(n) = stream.read(&mut buf) {
            let _ = stream.write_all(&buf[..n]);
        }
    });

    let mut core = CompanionCore::new(1, None);
    let stream_id = 1u64;
    let open = core.handle(req(
        1,
        "tun-open",
        DvcOp::TunnelOpen {
            stream_id,
            guest_port: port,
        },
    ));
    assert!(matches!(open.payload, DvcPayload::Ok { .. }));
    assert!(core.is_busy());

    // Send "ping" and collect any bytes returned immediately or on follow-up polls.
    let send = core.handle(req(
        1,
        "tun-send",
        DvcOp::TunnelData {
            stream_id,
            data_base64: STANDARD.encode(b"ping"),
        },
    ));
    let mut echoed = Vec::new();
    let DvcPayload::Ok { result: send_res } = send.payload else {
        panic!("expected Ok from TunnelData send");
    };
    echoed.extend_from_slice(
        &STANDARD
            .decode(send_res["dataBase64"].as_str().unwrap())
            .unwrap(),
    );

    let mut attempt = 0u32;
    while echoed != b"ping" && attempt < 40 {
        attempt += 1;
        let poll = core.handle(req(
            1,
            &format!("tun-poll-{attempt}"),
            DvcOp::TunnelData {
                stream_id,
                data_base64: String::new(),
            },
        ));
        if let DvcPayload::Ok { result } = poll.payload {
            let chunk = STANDARD
                .decode(result["dataBase64"].as_str().unwrap())
                .unwrap();
            echoed.extend_from_slice(&chunk);
            if echoed == b"ping" || result["eof"].as_bool() == Some(true) {
                break;
            }
        }
        thread::sleep(Duration::from_millis(15));
    }
    assert_eq!(echoed, b"ping");

    // Open a second tunnel held open by a peer so epoch bump teardown is verified deterministically.
    let listener2 = TcpListener::bind("127.0.0.1:0").unwrap();
    let port2 = listener2.local_addr().unwrap().port();
    let holder = thread::spawn(move || {
        if let Ok((mut s, _)) = listener2.accept() {
            let mut b = [0u8; 8];
            let _ = s.read(&mut b);
        }
    });
    let stream_id2 = 2u64;
    let open2 = core.handle(req(
        1,
        "tun-open-2",
        DvcOp::TunnelOpen {
            stream_id: stream_id2,
            guest_port: port2,
        },
    ));
    assert!(matches!(open2.payload, DvcPayload::Ok { .. }));
    assert!(core.is_busy());

    // Channel epoch bump automatically closes old-epoch tunnels!
    core.set_channel_epoch(2);
    assert!(!core.is_busy());
    let after_bump = core.handle(req(
        2,
        "tun-close-old",
        DvcOp::TunnelClose {
            stream_id: stream_id2,
        },
    ));
    assert!(matches!(
        after_bump.payload,
        DvcPayload::Error {
            code: DvcErrorCode::NotFound,
            ..
        }
    ));
    let _ = echo.join();
    let _ = holder.join();
}

#[test]
fn window_list_filtering_combines_title_and_process_and_reports_truncation() {
    use rdp_use_companion::sensing::{RawWindowEntry, WindowBounds, filter_window_entries};

    let sample = vec![
        RawWindowEntry {
            window_ref: "0x1".into(),
            hwnd: "0x1".into(),
            title: "Settings — Windows".into(),
            pid: 100,
            process_name: "ApplicationFrameHost.exe".into(),
            visible: true,
            foreground: false,
            bounds: Some(WindowBounds {
                x: 0,
                y: 0,
                width: 800,
                height: 600,
            }),
        },
        RawWindowEntry {
            window_ref: "0x2".into(),
            hwnd: "0x2".into(),
            title: "PowerShell 7".into(),
            pid: 200,
            process_name: "WindowsTerminal.exe".into(),
            visible: true,
            foreground: true,
            bounds: None,
        },
        RawWindowEntry {
            window_ref: "0x3".into(),
            hwnd: "0x3".into(),
            title: "PowerShell 7 — Admin".into(),
            pid: 201,
            process_name: "WindowsTerminal.exe".into(),
            visible: true,
            foreground: false,
            bounds: None,
        },
    ];

    let (both, trunc_both) = filter_window_entries(
        sample.clone(),
        Some("powershell"),
        Some("windowsterminal"),
        10,
    );
    assert_eq!(both.len(), 2);
    assert!(!trunc_both);
    assert_eq!(both[0].window_ref, "0x2");
    assert!(both[0].foreground);

    // Explicit truncation when cap is exceeded.
    let (capped, trunc_cap) = filter_window_entries(sample, Some("powershell"), None, 1);
    assert_eq!(capped.len(), 1);
    assert!(trunc_cap);
}

#[test]
fn uia_snapshot_suppresses_password_values_even_against_query_probes_and_supports_compact() {
    use rdp_use_companion::sensing::{
        RawUiaElement, UiaSnapshotOptions, WindowBounds, shape_uia_snapshot,
    };

    let raw = vec![
        RawUiaElement {
            depth: 0,
            control_type_id: 50032, // Window
            name: "Sign in".into(),
            automation_id: "LoginWindow".into(),
            class_name: "Chrome_WidgetWin_1".into(),
            is_enabled: true,
            is_offscreen: false,
            is_keyboard_focusable: false,
            has_keyboard_focus: false,
            is_password: false,
            value: None,
            bounds: Some(WindowBounds {
                x: 10,
                y: 20,
                width: 400,
                height: 300,
            }),
        },
        RawUiaElement {
            depth: 1,
            control_type_id: 50004, // Edit (password)
            name: "Password".into(),
            automation_id: "pwdBox".into(),
            class_name: "Edit".into(),
            is_enabled: true,
            is_offscreen: false,
            is_keyboard_focusable: true,
            has_keyboard_focus: true,
            is_password: true,
            value: Some("SuperSecret123!".into()),
            bounds: None,
        },
        RawUiaElement {
            depth: 1,
            control_type_id: 50000, // Button
            name: "Continue".into(),
            automation_id: "submitBtn".into(),
            class_name: "Button".into(),
            is_enabled: true,
            is_offscreen: false,
            is_keyboard_focusable: true,
            has_keyboard_focus: false,
            is_password: false,
            value: None,
            bounds: None,
        },
    ];

    // Password value must never be returned OR matched as a query oracle.
    let (oracle, _) = shape_uia_snapshot(
        raw.clone(),
        &UiaSnapshotOptions {
            query: Some("SuperSecret".into()),
            interactive_only: false,
            compact: false,
            max_nodes: 16,
        },
        false,
    );
    assert!(
        oracle.is_empty(),
        "query probe must not match suppressed password value"
    );

    // Interactive-only + compact omits non-interactive Window container and suppresses password value.
    let (nodes, truncated) = shape_uia_snapshot(
        raw,
        &UiaSnapshotOptions {
            query: None,
            interactive_only: true,
            compact: true,
            max_nodes: 1,
        },
        false,
    );
    assert!(truncated);
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0]["index"], 0);
    assert_eq!(nodes[0]["controlType"], "Edit");
    assert_eq!(nodes[0]["isPassword"], true);
    assert_eq!(nodes[0]["valueSuppressed"], true);
    assert!(nodes[0].get("value").is_none());
}

#[test]
fn desktop_state_keyboard_layout_and_ime_classification_handle_secure_desktop_and_cjk() {
    use rdp_use_companion::sensing::{
        classify_desktop_state, describe_ime_state, describe_keyboard_layout,
    };

    assert_eq!(
        classify_desktop_state(Some("Default"), false),
        "interactive"
    );
    assert_eq!(
        classify_desktop_state(Some("Winlogon"), false),
        "secure_desktop"
    );
    assert_eq!(classify_desktop_state(None, true), "secure_desktop");
    assert_eq!(
        classify_desktop_state(Some("Screen-saver"), false),
        "screensaver"
    );
    assert_eq!(classify_desktop_state(None, false), "unavailable");

    let zh = describe_keyboard_layout(0x0804_0804);
    assert_eq!(zh["languageId"], "0x0804");
    assert_eq!(zh["languageTag"], "zh-CN");

    let ime_native = describe_ime_state(Some(true), Some(0x0001));
    assert_eq!(ime_native["open"], true);
    assert_eq!(ime_native["mode"], "native");
    assert_eq!(ime_native["native"], true);

    let ime_closed = describe_ime_state(Some(false), Some(0x0000));
    assert_eq!(ime_closed["mode"], "closed");
}

#[cfg(unix)]
mod retained_commands {
    use std::{
        thread,
        time::{Duration, Instant},
    };

    use rdp_use_companion::CompanionCore;
    use rdp_use_protocol::dvc::{DvcErrorCode, DvcOp, DvcPayload, ElevationMode};
    use serde_json::Value;

    use super::req;

    fn run_op(executable: &str, args: &[&str], wait_ms: u32) -> DvcOp {
        DvcOp::CommandRun {
            executable: executable.into(),
            args: args.iter().map(|a| (*a).to_owned()).collect(),
            cwd: None,
            env: Default::default(),
            elevation: ElevationMode::Limited,
            wait_ms,
            timeout_ms: 0,
        }
    }

    fn ok(core: &mut CompanionCore, request_id: &str, op: DvcOp) -> Value {
        match core.handle(req(1, request_id, op)).payload {
            DvcPayload::Ok { result } => result,
            DvcPayload::Error { code, message } => panic!("{request_id}: {code:?} {message}"),
        }
    }

    /// Polls `command_read` from `cursor` until the run exits and its output pipes drain.
    fn read_until_exit(core: &mut CompanionCore, run_id: &str, mut cursor: u64) -> (Value, String) {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut stdout = String::new();
        let mut n = 0;
        loop {
            n += 1;
            let res = ok(
                core,
                &format!("read-{n}"),
                DvcOp::CommandRead {
                    run_id: run_id.to_owned(),
                    cursor,
                },
            );
            stdout.push_str(res["stdout"].as_str().unwrap());
            let advanced = res["cursor"].as_u64().unwrap() != cursor;
            cursor = res["cursor"].as_u64().unwrap();
            if res["running"] == false && res["outputComplete"] == true && !advanced {
                return (res, stdout);
            }
            assert!(Instant::now() < deadline, "command did not exit in time");
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn bounded_wait_keeps_running_and_stdin_eof_completes_resumable_read() {
        let mut core = CompanionCore::new(1, None);
        let started = ok(&mut core, "run-cat", run_op("cat", &[], 100));
        assert_eq!(started["running"], true);
        assert_eq!(started["exitCode"], Value::Null);
        let run_id = started["runId"].as_str().unwrap().to_owned();

        let fed = ok(
            &mut core,
            "stdin-1",
            DvcOp::CommandStdin {
                run_id: run_id.clone(),
                data: "hello\n".into(),
                eof: true,
            },
        );
        assert_eq!(fed["bytesAccepted"], 6);
        assert_eq!(fed["eof"], true);

        let cursor = started["cursor"].as_u64().unwrap();
        let (done, stdout) = read_until_exit(&mut core, &run_id, cursor);
        assert_eq!(stdout, "hello\n");
        assert_eq!(done["exitCode"], 0);
        assert_eq!(done["gap"], false);
        assert_eq!(done["timedOut"], false);
        assert_eq!(done["cleanup"], "none");

        // Stdin of an exited run is rejected rather than silently dropped.
        let late = core.handle(req(
            1,
            "stdin-2",
            DvcOp::CommandStdin {
                run_id,
                data: "x".into(),
                eof: false,
            },
        ));
        assert!(matches!(
            late.payload,
            DvcPayload::Error {
                code: DvcErrorCode::Conflict,
                ..
            }
        ));
    }

    #[test]
    fn command_run_request_id_replays_and_rejects_conflicts() {
        let mut core = CompanionCore::new(1, None);
        let first = ok(&mut core, "cmd-1", run_op("true", &[], 0));
        let replay = ok(&mut core, "cmd-1", run_op("true", &[], 0));
        assert_eq!(first["runId"], replay["runId"]);

        let conflict = core.handle(req(1, "cmd-1", run_op("true", &["extra"], 0)));
        assert!(matches!(
            conflict.payload,
            DvcPayload::Error {
                code: DvcErrorCode::RequestIdConflict,
                ..
            }
        ));
    }

    #[test]
    fn command_cancel_reports_explicit_cleanup_and_stops_process() {
        let mut core = CompanionCore::new(1, None);
        let started = ok(&mut core, "run-sleep", run_op("sleep", &["30"], 50));
        assert_eq!(started["running"], true);
        let run_id = started["runId"].as_str().unwrap().to_owned();

        let cancelled = ok(
            &mut core,
            "cancel-1",
            DvcOp::CommandCancel {
                run_id: run_id.clone(),
            },
        );
        let cleanup = cancelled["cleanup"].as_str().unwrap();
        assert!(["observed", "pending", "unknown"].contains(&cleanup));

        let (done, _) = read_until_exit(&mut core, &run_id, 0);
        assert_eq!(done["running"], false);
        assert_eq!(done["cleanup"], "observed");
        assert_ne!(done["exitCode"], 0);
    }

    #[test]
    fn command_read_reports_gap_after_output_exceeds_retention() {
        let mut core = CompanionCore::new(1, None);
        let done = ok(
            &mut core,
            "run-flood",
            run_op("head", &["-c", "600000", "/dev/zero"], 10_000),
        );
        assert_eq!(done["running"], false);
        assert_eq!(done["exitCode"], 0);
        assert_eq!(done["cursor"], 600_000);
        assert_eq!(done["gap"], true);
        let retained = done["stdout"].as_str().unwrap().len();
        assert!(retained > 0 && retained <= 512 * 1024);

        // Reading from a retained cursor reports no gap and only the remaining bytes.
        let tail = ok(
            &mut core,
            "read-tail",
            DvcOp::CommandRead {
                run_id: done["runId"].as_str().unwrap().to_owned(),
                cursor: 599_000,
            },
        );
        assert_eq!(tail["gap"], false);
        assert_eq!(tail["stdout"].as_str().unwrap().len(), 1_000);
    }

    #[test]
    fn command_stdin_refuses_writes_beyond_queue_budget_as_busy() {
        let mut core = CompanionCore::new(1, None);
        // `sleep` never reads stdin, so the first write blocks once the pipe buffer fills.
        let started = ok(&mut core, "run-noread", run_op("sleep", &["30"], 50));
        let run_id = started["runId"].as_str().unwrap().to_owned();
        let stdin = |data: String| DvcOp::CommandStdin {
            run_id: run_id.clone(),
            data,
            eof: false,
        };
        let chunk = "x".repeat(100 * 1024);

        ok(&mut core, "stdin-1", stdin(chunk.clone()));
        ok(&mut core, "stdin-2", stdin(chunk.clone()));
        let refused = core.handle(req(1, "stdin-3", stdin(chunk)));
        assert!(matches!(
            refused.payload,
            DvcPayload::Error {
                code: DvcErrorCode::Busy,
                ..
            }
        ));
        // A write that still fits the budget is accepted.
        let fits = ok(&mut core, "stdin-4", stdin("y".repeat(1024)));
        assert_eq!(fits["bytesAccepted"], 1024);

        ok(
            &mut core,
            "cancel-noread",
            DvcOp::CommandCancel {
                run_id: run_id.clone(),
            },
        );
        read_until_exit(&mut core, &run_id, 0);
    }

    #[test]
    fn command_output_keeps_multibyte_utf8_split_across_reads_intact() {
        let mut core = CompanionCore::new(1, None);
        // "€" (E2 82 AC) is written in two parts separated by a pause, so the companion reads
        // the first two bytes before the last one arrives.
        let started = ok(
            &mut core,
            "run-split",
            run_op(
                "sh",
                &["-c", r"printf '\342\202'; sleep 0.3; printf '\254\n'"],
                100,
            ),
        );
        assert_eq!(started["running"], true);
        assert_eq!(started["stdout"], "");
        let run_id = started["runId"].as_str().unwrap().to_owned();
        let cursor = started["cursor"].as_u64().unwrap();

        let (done, stdout) = read_until_exit(&mut core, &run_id, cursor);
        assert_eq!(stdout, "€\n");
        assert_eq!(done["exitCode"], 0);
        assert_eq!(done["outputError"], Value::Null);
    }

    #[test]
    fn update_status_reports_busy_while_command_runs() {
        let mut core = CompanionCore::new(1, None);
        let started = ok(&mut core, "run-busy", run_op("sleep", &["30"], 50));
        let status = ok(&mut core, "status-1", DvcOp::UpdateStatus);
        assert_eq!(status["busy"], true);
        assert!(status["activeCommands"].as_u64().unwrap() >= 1);

        let run_id = started["runId"].as_str().unwrap().to_owned();
        ok(
            &mut core,
            "cancel-busy",
            DvcOp::CommandCancel {
                run_id: run_id.clone(),
            },
        );
        read_until_exit(&mut core, &run_id, 0);
        let idle = ok(&mut core, "status-2", DvcOp::UpdateStatus);
        assert_eq!(idle["activeCommands"], 0);
        assert_eq!(idle["busy"], false);
    }
}
