use std::{
    collections::BTreeSet,
    fs,
    io::{BufRead, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
};

use rdp_use_daemon::{
    Caller, DaemonConfig, DaemonCore, DaemonError, OpenSessionRequest,
    mcp::{
        ClientConfig, DaemonClient, DaemonStateFile, read_daemon_state, run_mcp_loop,
        write_daemon_state,
    },
    server::{AgentAccess, ServerConfig, serve},
};
use rdp_use_protocol::{RecordingDetail, SessionSummary, ipc::DirectRdpAuth};
use serde_json::{Value, json};
use tokio::{io::BufReader, net::TcpListener};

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

/// Writes a credentials file that signs alice in to the mock server.
fn credentials_file(dir: &Path) -> PathBuf {
    write_credentials(
        dir,
        json!([{
            "targetId": "direct-rdp://127.0.0.1:3389", "user": "alice", "password": "test-password"
        }]),
    )
}

fn write_credentials(dir: &Path, entries: Value) -> PathBuf {
    fs::create_dir_all(dir).unwrap();
    let path = dir.join("credentials.json");
    let mut file = fs::OpenOptions::new();
    file.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        file.mode(0o600);
    }
    serde_json::to_writer(file.open(&path).unwrap(), &entries).unwrap();
    path
}

async fn rpc(
    writer: &mut (impl tokio::io::AsyncWriteExt + Unpin),
    reader: &mut (impl tokio::io::AsyncBufReadExt + Unpin),
    req: Value,
) -> Value {
    let mut line = serde_json::to_vec(&req).unwrap();
    line.push(b'\n');
    writer.write_all(&line).await.unwrap();
    writer.flush().await.unwrap();
    let mut resp = String::new();
    reader.read_line(&mut resp).await.unwrap();
    serde_json::from_str(&resp).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_stdio_end_to_end_session_observe_input_trajectory_close() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let token = "mcp-test-token-12345".to_owned();
    let scratch = std::env::temp_dir().join(format!("rdp-use-mcp-{}", uuid::Uuid::new_v4()));

    let mut daemon_cfg = DaemonConfig {
        rdp_credentials_file: Some(credentials_file(&scratch)),
        ..DaemonConfig::default()
    };
    daemon_cfg.worker.binary = mock_worker_bin();
    daemon_cfg.worker.args = vec!["--backend".into(), "mock".into()];
    daemon_cfg.vault_path = None;

    let server_handle = tokio::spawn(serve(
        listener,
        Arc::new(DaemonCore::new(daemon_cfg)),
        ServerConfig {
            token: Some(token.clone()),
            agent: None,
            viewer_dir: None,
        },
    ));

    let client = DaemonClient::new(format!("http://{addr}"), token).unwrap();

    // Drive an in-memory bidirectional MCP stdio session (initialize -> tools/list -> open -> observe -> input -> observe delta -> trajectory -> close)
    let (client_io, server_io) = tokio::io::duplex(256 * 1024);
    let (server_read, server_write) = tokio::io::split(server_io);
    let mcp_task = tokio::spawn(run_mcp_loop(
        client,
        BufReader::new(server_read),
        server_write,
    ));

    let (client_read, mut client_write) = tokio::io::split(client_io);
    let mut reader = BufReader::new(client_read);

    // 1. initialize
    let init = rpc(
        &mut client_write,
        &mut reader,
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
    )
    .await;
    assert_eq!(init["result"]["serverInfo"]["name"], "rdp-use");

    // 2. tools/list
    let tools = rpc(
        &mut client_write,
        &mut reader,
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
    )
    .await;
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(names.contains(&"session_open"));
    assert!(names.contains(&"desktop_observe"));
    assert!(names.contains(&"desktop_input"));
    assert!(names.contains(&"trajectory_list"));

    // 3. session_open
    let open = rpc(
        &mut client_write,
        &mut reader,
        json!({
            "jsonrpc":"2.0","id":3,"method":"tools/call",
            "params":{
                "name":"session_open",
                "arguments":{"targetId":"direct-rdp://127.0.0.1:3389","user":"alice","width":640,"height":480}
            }
        }),
    )
    .await;
    assert!(
        open["result"].get("isError").is_none(),
        "open failed: {open}"
    );

    // 4. desktop_observe (full frame -> returns text metadata + PNG image block)
    let obs1 = rpc(
        &mut client_write,
        &mut reader,
        json!({
            "jsonrpc":"2.0","id":4,"method":"tools/call",
            "params":{"name":"desktop_observe","arguments":{"targetId":"direct-rdp://127.0.0.1:3389"}}
        }),
    )
    .await;
    let content = obs1["result"]["content"].as_array().unwrap();
    assert_eq!(content.len(), 2, "expected metadata text + PNG image block");
    assert_eq!(content[1]["type"], "image");
    assert_eq!(content[1]["mimeType"], "image/png");
    let meta1: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
    let obs1_id = meta1["observationId"].as_str().unwrap().to_owned();

    // 5. desktop_input
    let input = rpc(
        &mut client_write,
        &mut reader,
        json!({
            "jsonrpc":"2.0","id":5,"method":"tools/call",
            "params":{
                "name":"desktop_input",
                "arguments":{
                    "targetId":"direct-rdp://127.0.0.1:3389",
                    "observationId": obs1_id,
                    "generation": 1,
                    "actions":[{"type":"click","x":100,"y":100},{"type":"type","text":"hi"}]
                }
            }
        }),
    )
    .await;
    assert!(
        input["result"].get("isError").is_none(),
        "input failed: {input}"
    );

    // 6. trajectory_list
    let traj = rpc(
        &mut client_write,
        &mut reader,
        json!({
            "jsonrpc":"2.0","id":6,"method":"tools/call",
            "params":{"name":"trajectory_list","arguments":{"targetId":"direct-rdp://127.0.0.1:3389"}}
        }),
    )
    .await;
    let traj_json: Value =
        serde_json::from_str(traj["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(traj_json["events"].as_array().unwrap().len() >= 3);

    // 7. Companion DVC over MCP -> Daemon -> Worker IPC -> CompanionCore!
    let ginfo = rpc(
        &mut client_write,
        &mut reader,
        json!({
            "jsonrpc":"2.0","id":60,"method":"tools/call",
            "params":{"name":"guest_info","arguments":{"targetId":"direct-rdp://127.0.0.1:3389"}}
        }),
    )
    .await;
    assert!(
        ginfo["result"].get("isError").is_none(),
        "guest_info failed: {ginfo}"
    );

    let t_create = rpc(
        &mut client_write,
        &mut reader,
        json!({
            "jsonrpc":"2.0","id":61,"method":"tools/call",
            "params":{
                "name":"terminal_create",
                "arguments":{"targetId":"direct-rdp://127.0.0.1:3389","requestId":"mcp-term-1","cols":100,"rows":30}
            }
        }),
    )
    .await;
    let t1: Value =
        serde_json::from_str(t_create["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let term_id = t1["result"]["terminalId"].as_str().unwrap().to_owned();

    // Exact retry with same requestId returns identical terminalId!
    let t_retry = rpc(
        &mut client_write,
        &mut reader,
        json!({
            "jsonrpc":"2.0","id":62,"method":"tools/call",
            "params":{
                "name":"terminal_create",
                "arguments":{"targetId":"direct-rdp://127.0.0.1:3389","requestId":"mcp-term-1","cols":100,"rows":30}
            }
        }),
    )
    .await;
    let t2: Value =
        serde_json::from_str(t_retry["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(t2["result"]["terminalId"], term_id);

    // 8. session_close
    let close = rpc(
        &mut client_write,
        &mut reader,
        json!({
            "jsonrpc":"2.0","id":7,"method":"tools/call",
            "params":{"name":"session_close","arguments":{"targetId":"direct-rdp://127.0.0.1:3389"}}
        }),
    )
    .await;
    assert!(
        close["result"].get("isError").is_none(),
        "close failed: {close}"
    );

    drop(client_write);
    drop(reader);
    mcp_task.await.unwrap().unwrap();
    server_handle.abort();
    let _ = fs::remove_dir_all(&scratch);
}

async fn call_tool(
    writer: &mut (impl tokio::io::AsyncWriteExt + Unpin),
    reader: &mut (impl tokio::io::AsyncBufReadExt + Unpin),
    id: u64,
    name: &str,
    arguments: Value,
) -> Value {
    let response = rpc(
        writer,
        reader,
        json!({
            "jsonrpc":"2.0","id":id,"method":"tools/call",
            "params":{"name":name,"arguments":arguments}
        }),
    )
    .await;
    assert_eq!(response["id"], id, "response id mismatch: {response}");
    assert!(
        response.get("error").is_none(),
        "tools/call returned a JSON-RPC error: {response}"
    );
    assert!(
        response.get("result").is_some_and(Value::is_object),
        "tools/call must return an object result: {response}"
    );
    response["result"].clone()
}

fn tool_json(result: &Value) -> Value {
    assert!(result.get("isError").is_none(), "tool failed: {result}");
    serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_acts_as_the_agent_and_yields_to_a_person() {
    const TARGET: &str = "direct-rdp://127.0.0.1:3389";
    const PASSWORD: &str = "mcp-sign-in-password-c04e";
    const SECRET: &str = "mcp-login-screen-secret-91b7";
    const OPERATOR_TOKEN: &str = "operator-token-for-tests";
    const AGENT_TOKEN: &str = "agent-token-for-tests";

    let scratch = std::env::temp_dir().join(format!("rdp-use-mcp-{}", uuid::Uuid::new_v4()));
    let state_dir = scratch.join("state");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    write_daemon_state(
        &state_dir,
        &DaemonStateFile {
            url: url.clone(),
            operator_token: OPERATOR_TOKEN.to_owned(),
            agent_token: AGENT_TOKEN.to_owned(),
            pid: std::process::id(),
        },
    )
    .unwrap();
    let credentials = write_credentials(
        &scratch,
        json!([{
            "targetId": TARGET, "user": "alice", "password": PASSWORD, "domain": "CONTOSO",
            "secrets": {"login": SECRET}
        }]),
    );
    let guest_input = scratch.join("guest-input.jsonl");
    let mut daemon_cfg = DaemonConfig {
        recording: RecordingDetail::Full,
        recording_dir: scratch.join("recordings"),
        rdp_credentials_file: Some(credentials),
        ..DaemonConfig::default()
    };
    daemon_cfg.worker.binary = mock_worker_bin();
    daemon_cfg.worker.args = vec![
        "--backend".into(),
        "mock".into(),
        "--input-log".into(),
        guest_input.clone().into(),
    ];
    let server_handle = tokio::spawn(serve(
        listener,
        Arc::new(DaemonCore::new(daemon_cfg)),
        ServerConfig {
            token: Some(OPERATOR_TOKEN.to_owned()),
            agent: Some(AgentAccess {
                token: AGENT_TOKEN.to_owned(),
                targets: None,
            }),
            viewer_dir: None,
        },
    ));

    // Exactly how `rdp-use mcp` finds a running daemon.
    let client = DaemonClient::connect_or_start(&ClientConfig {
        caller: Caller::Agent,
        daemon_url: None,
        token: None,
        state_dir,
        autostart: false,
        daemon_bin: None,
    })
    .await
    .unwrap();
    let person = DaemonClient::new(url.clone(), OPERATOR_TOKEN.to_owned()).unwrap();
    let agent = DaemonClient::new(url, AGENT_TOKEN.to_owned()).unwrap();
    let (client_io, server_io) = tokio::io::duplex(4 * 1024 * 1024);
    let (server_read, server_write) = tokio::io::split(server_io);
    let mcp_task = tokio::spawn(run_mcp_loop(
        client,
        BufReader::new(server_read),
        server_write,
    ));
    let (client_read, mut w) = tokio::io::split(client_io);
    let mut r = BufReader::new(client_read);

    // Every argument that tools/list declares for session_open is accepted.
    let tools = rpc(
        &mut w,
        &mut r,
        json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}),
    )
    .await;
    let declared: BTreeSet<_> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "session_open")
        .unwrap()["inputSchema"]["properties"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    let arguments = json!({
        "targetId": TARGET, "user": "alice",
        "tlsFingerprint": format!("sha256:{}", "a".repeat(64)), "force": false,
        "width": 640, "height": 480, "clipboard": true, "reducedEffects": false
    });
    assert_eq!(
        arguments
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<BTreeSet<_>>(),
        declared
    );
    for credentials in [
        json!({"password": PASSWORD}),
        json!({"directAuth": {"username": "alice", "password": PASSWORD}}),
    ] {
        let mut misplaced = arguments.clone();
        misplaced
            .as_object_mut()
            .unwrap()
            .extend(credentials.as_object().unwrap().clone());
        let result = call_tool(&mut w, &mut r, 2, "session_open", misplaced).await;
        assert_eq!(result["isError"], true);
        assert!(!result.to_string().contains(PASSWORD));
    }
    let bypass = agent
        .post_json(
            "/sessions/open",
            &json!({"targetId": TARGET, "user": "alice", "directAuth": {
                "username": "alice", "password": PASSWORD
            }}),
        )
        .await
        .unwrap_err();
    assert!(bypass.contains("FORBIDDEN"));
    assert!(!bypass.contains(PASSWORD));
    // A malformed request is told which field is wrong, but gets no value back.
    let mut malformed = arguments.clone();
    malformed["width"] = json!("800");
    let refused = call_tool(&mut w, &mut r, 20, "session_open", malformed).await;
    let refusal = refused["content"][0]["text"].as_str().unwrap();
    assert!(
        refusal.contains("width: expected u32") && !refusal.contains("800"),
        "{refusal}"
    );
    let quoted = format!("{PASSWORD}, expected invalid type: {PASSWORD}");
    for (field, auth) in [
        ("directAuth: expected", json!(quoted)),
        (
            "directAuth.domain: expected",
            json!({"username": "alice", "password": PASSWORD, "domain": [quoted]}),
        ),
        ("missing field `username`", json!({"password": PASSWORD})),
    ] {
        let refusal = person
            .post_json(
                "/sessions/open",
                &json!({"targetId": TARGET, "user": "alice", "directAuth": auth}),
            )
            .await
            .unwrap_err();
        assert!(
            refusal.contains("INVALID_REQUEST")
                && refusal.contains(field)
                && !refusal.contains(PASSWORD),
            "{refusal}"
        );
    }
    let unconfigured = call_tool(
        &mut w,
        &mut r,
        3,
        "session_open",
        json!({"targetId": TARGET, "user": "bob"}),
    )
    .await;
    assert!(
        unconfigured
            .to_string()
            .contains("DIRECT_RDP_AUTH_REQUIRED")
    );
    let open = call_tool(&mut w, &mut r, 4, "session_open", arguments).await;
    assert_eq!(tool_json(&open)["humanTakeover"], false);

    // The person takes over; the agent sees it and is told why its input is refused.
    let takeover = format!(
        "/sessions/{}/takeover",
        percent_encoding::utf8_percent_encode(TARGET, percent_encoding::NON_ALPHANUMERIC)
    );
    person
        .post_json(&takeover, &json!({ "active": true }))
        .await
        .unwrap();
    let sessions = call_tool(&mut w, &mut r, 4, "session_list", json!({})).await;
    assert_eq!(tool_json(&sessions)["sessions"][0]["humanTakeover"], true);
    let observed = call_tool(
        &mut w,
        &mut r,
        5,
        "desktop_observe",
        json!({"targetId": TARGET}),
    )
    .await;
    let observed = tool_json(&observed);
    assert_eq!(observed["humanTakeover"], true);
    let input = json!({
        "targetId": TARGET, "observationId": observed["observationId"],
        "generation": observed["generation"], "actions": [{"type": "type", "text": "from the agent"}]
    });
    for (id, name, args) in [
        (6, "desktop_input", input.clone()),
        (7, "clipboard_read", json!({"targetId": TARGET})),
        (
            8,
            "clipboard_write",
            json!({"targetId": TARGET, "text": "x"}),
        ),
        (
            9,
            "window_activate",
            json!({"targetId": TARGET, "windowRef": "0x1"}),
        ),
        (10, "session_close", json!({"targetId": TARGET})),
    ] {
        let refused = call_tool(&mut w, &mut r, id, name, args).await;
        assert!(
            refused["isError"] == true
                && refused["content"][0]["text"]
                    .as_str()
                    .is_some_and(|text| text.contains("HUMAN_TAKEOVER")),
            "{name} must yield to the person: {refused}"
        );
    }
    let info = call_tool(
        &mut w,
        &mut r,
        11,
        "guest_info",
        json!({"targetId": TARGET}),
    )
    .await;
    tool_json(&info);
    person
        .post_json(&takeover, &json!({ "active": false }))
        .await
        .unwrap();
    let delivered = call_tool(&mut w, &mut r, 12, "desktop_input", input.clone()).await;
    assert_eq!(tool_json(&delivered)["outcome"], "completed");

    // A secret reaches the guest by its name; the agent sees neither its text nor its length.
    let mut secret_input = input;
    secret_input["actions"] = json!([{"type": "type_secret", "name": "other"}]);
    let unknown = call_tool(&mut w, &mut r, 18, "desktop_input", secret_input.clone()).await;
    let refusal = unknown["content"][0]["text"].as_str().unwrap();
    assert!(
        unknown["isError"] == true
            && refusal.contains("SECRET_REQUIRED")
            && refusal.contains("login"),
        "{unknown}"
    );
    secret_input["actions"] = json!([
        {"type": "type_secret", "name": "login"}, {"type": "key", "key": "Enter"}
    ]);
    let typed = call_tool(&mut w, &mut r, 19, "desktop_input", secret_input).await;
    assert_eq!(tool_json(&typed)["outcome"], "completed");
    assert!(!unknown.to_string().contains(SECRET) && !typed.to_string().contains(SECRET));
    assert!(fs::read_to_string(&guest_input).unwrap().contains(SECRET));

    // The agent has the operator's authority: only the missing sign-in stops this.
    let box_power = json!({
        "devCenterUri": "https://example.devcenter.azure.com", "projectName": "p",
        "name": "box", "action": "start"
    });
    let power = call_tool(&mut w, &mut r, 13, "box_power", box_power).await;
    assert!(
        power["content"][0]["text"]
            .as_str()
            .is_some_and(|text| text.contains("DEVCENTER_AUTH_REQUIRED")),
        "{power}"
    );

    // The recording attributes every step and never holds the sign-in password.
    let recordings = call_tool(&mut w, &mut r, 14, "recording_list", json!({})).await;
    let recording_id = tool_json(&recordings)["recordings"][0]["recordingId"].clone();
    let first = call_tool(
        &mut w,
        &mut r,
        15,
        "recording_read",
        json!({"recordingId": recording_id, "limit": 1}),
    )
    .await;
    let first = tool_json(&first);
    assert_eq!(first["events"].as_array().unwrap().len(), 1);
    assert_eq!(first["more"], true);
    let rest = call_tool(
        &mut w,
        &mut r,
        16,
        "recording_read",
        json!({"recordingId": recording_id, "afterSeq": first["events"][0]["seq"]}),
    )
    .await;
    let rest = tool_json(&rest);
    assert_eq!(rest["more"], false);
    let events = rest["events"].as_array().unwrap();
    assert_eq!(events[0]["seq"], 2, "paging neither skips nor repeats");
    for event in events {
        let expected = if event["op"] == "human_takeover" {
            "local-operator"
        } else {
            "agent"
        };
        assert_eq!(event["caller"], expected, "{event}");
    }
    let frame_ref = events
        .iter()
        .find(|event| event["op"] == "desktop_input" && event["outcome"] == "admitted")
        .unwrap()["frameRef"]
        .clone();
    let frame = call_tool(
        &mut w,
        &mut r,
        17,
        "recording_frame",
        json!({"frameRef": frame_ref}),
    )
    .await;
    assert_eq!(frame["content"][0]["type"], "image", "{frame}");
    let log = scratch
        .join("recordings")
        .join(recording_id.as_str().unwrap())
        .join("events.jsonl");
    let log = fs::read_to_string(log).unwrap();
    assert!(log.contains(r#"{"type":"type_secret","name":"login"}"#));
    assert!(!log.contains(PASSWORD) && !log.contains(SECRET));

    drop(w);
    drop(r);
    mcp_task.await.unwrap().unwrap();
    server_handle.abort();
    let _ = fs::remove_dir_all(&scratch);
}

#[test]
fn a_daemon_that_mcp_starts_by_itself_finds_the_credentials_file() {
    let scratch = std::env::temp_dir().join(format!("rdp-use-mcp-{}", uuid::Uuid::new_v4()));
    let state_dir = scratch.join("state");
    let mut mcp = Command::new(env!("CARGO_BIN_EXE_rdp-use"));
    for variable in [
        "RDP_USE_DAEMON_URL",
        "RDP_USE_AGENT_TOKEN",
        "RDP_USE_AGENT_TARGETS",
    ] {
        mcp.env_remove(variable);
    }
    let mut mcp = mcp
        .args(["mcp", "--state-dir"])
        .arg(&state_dir)
        .env("RDP_USE_RDP_CREDENTIALS_FILE", credentials_file(&scratch))
        .env("RDP_USE_WORKER_BIN", mock_worker_bin())
        .env("RDP_USE_WORKER_BACKEND", "mock")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let open = json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
            "name": "session_open",
            "arguments": {"targetId": "direct-rdp://127.0.0.1:3389", "user": "alice"}
        }
    });
    writeln!(mcp.stdin.take().unwrap(), "{open}").unwrap();
    // Up to the first line only: on Windows, the daemon holds the pipe open as well.
    let mut response = String::new();
    std::io::BufReader::new(mcp.stdout.take().unwrap())
        .read_line(&mut response)
        .unwrap();
    mcp.wait().unwrap();

    let pid = read_daemon_state(&state_dir)
        .expect("a daemon was started")
        .pid;
    let stop = if cfg!(windows) {
        Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .status()
    } else {
        Command::new("sh")
            .args(["-c", &format!("kill {pid}")])
            .status()
    };
    assert!(stop.unwrap().success());
    let response: Value = serde_json::from_str(&response).unwrap();
    assert_eq!(tool_json(&response["result"])["state"], "connected");
    let _ = fs::remove_dir_all(&scratch);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_limited_to_targets_cannot_reach_beyond_them() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server_handle = tokio::spawn(serve(
        listener,
        Arc::new(DaemonCore::new(DaemonConfig::default())),
        ServerConfig {
            token: Some("operator-token".to_owned()),
            agent: Some(AgentAccess {
                token: "agent-token".to_owned(),
                targets: Some(["direct-rdp://allowed:3389".parse().unwrap()].into()),
            }),
            viewer_dir: None,
        },
    ));
    let agent = DaemonClient::new(url, "agent-token".to_owned()).unwrap();
    for (path, body) in [
        (
            "/sessions/open",
            json!({"targetId": "direct-rdp://other:3389", "user": "alice"}),
        ),
        (
            "/devbox/power",
            json!({
                "devCenterUri": "https://example.devcenter.azure.com", "projectName": "p",
                "name": "box", "action": "start"
            }),
        ),
    ] {
        let refused = agent.post_json(path, &body).await.unwrap_err();
        assert!(refused.contains("FORBIDDEN"), "{path}: {refused}");
    }
    server_handle.abort();
}

/// The note about changed session state that ends a tool result, if it has one.
fn state_note(result: &Value) -> Option<&str> {
    let last = result["content"].as_array()?.last()?["text"].as_str()?;
    last.starts_with("Session state changed").then_some(last)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_a_person_can_confirm_a_server_certificate() {
    const TARGET: &str = "direct-rdp://127.0.0.1:3389";
    let (first, second) = ("a1".repeat(32), "b2".repeat(32));
    let scratch = std::env::temp_dir().join(format!("rdp-use-cert-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&scratch).unwrap();
    let presented = scratch.join("presented-certificate");
    fs::write(&presented, &first).unwrap();

    let start = async || {
        let mut config = DaemonConfig {
            recording_dir: scratch.join("recordings"),
            certificates_path: Some(scratch.join("confirmed-certificates.json")),
            rdp_credentials_file: Some(credentials_file(&scratch)),
            recovery_backoffs: vec![std::time::Duration::from_millis(20); 3],
            ..DaemonConfig::default()
        };
        config.worker.binary = mock_worker_bin();
        config.worker.args = vec![
            "--backend".into(),
            "mock".into(),
            "--crash-on-input".into(),
            "--certificate-file".into(),
            presented.clone().into(),
        ];
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(serve(
            listener,
            Arc::new(DaemonCore::new(config)),
            ServerConfig {
                token: Some("operator-token".to_owned()),
                agent: Some(AgentAccess {
                    token: "agent-token".to_owned(),
                    targets: None,
                }),
                viewer_dir: None,
            },
        ));
        let client = |token: &str| DaemonClient::new(url.clone(), token.to_owned()).unwrap();
        (server, client("operator-token"), client("agent-token"))
    };
    let open = json!({ "targetId": TARGET, "user": "alice" });
    let given =
        |sha256: &str| json!({ "targetId": TARGET, "user": "alice", "tlsFingerprint": sha256 });
    let confirm = |sha256: &str| json!({ "targetId": TARGET, "sha256": sha256 });
    let path = format!(
        "/sessions/{}",
        percent_encoding::utf8_percent_encode(TARGET, percent_encoding::NON_ALPHANUMERIC)
    );
    const CONFIRM: &str = "/certificates/confirm";
    const PENDING: &str = "/certificates/pending";

    // The agent is stopped, does not see the fingerprint, and cannot ask for or confirm it.
    let (server, person, agent) = start().await;
    let refused = agent.post_json("/sessions/open", &open).await.unwrap_err();
    assert!(refused.contains("CERTIFICATE_UNCONFIRMED"), "{refused}");
    assert!(!refused.contains(&first), "{refused}");
    for refused in [
        agent.get_json(PENDING).await.unwrap_err(),
        agent
            .post_json(CONFIRM, &confirm(&first))
            .await
            .unwrap_err(),
    ] {
        assert!(refused.contains("FORBIDDEN"), "{refused}");
    }
    let refused = agent
        .post_json("/sessions/open", &given(&second))
        .await
        .unwrap_err();
    assert!(refused.contains("CERTIFICATE_MISMATCH"), "{refused}");
    assert!(!refused.contains(&first), "{refused}");

    // Naming the right certificate does not vouch for it either, unless the operator does so.
    let refused = agent
        .post_json("/sessions/open", &given(&first))
        .await
        .unwrap_err();
    assert!(refused.contains("CERTIFICATE_UNCONFIRMED"), "{refused}");
    person
        .post_json("/sessions/open", &given(&first))
        .await
        .unwrap();
    person
        .post_json(&format!("{path}/close"), &json!({}))
        .await
        .unwrap();

    // The person sees it, and can confirm only what the server presented.
    let waiting = person.get_json(PENDING).await.unwrap();
    assert_eq!(
        waiting["certificates"],
        json!([{ "targetId": TARGET, "sha256": first }])
    );
    person
        .post_json(CONFIRM, &confirm(&second))
        .await
        .unwrap_err();
    person.post_json(CONFIRM, &confirm(&first)).await.unwrap();
    assert_eq!(
        person.get_json(PENDING).await.unwrap()["certificates"],
        json!([])
    );
    agent.post_json("/sessions/open", &open).await.unwrap();
    server.abort();

    // The confirmation outlives the daemon.
    let (server, person, agent) = start().await;
    let session = agent.post_json("/sessions/open", &open).await.unwrap();

    // A connection that comes back with another certificate is not resumed.
    fs::write(&presented, &second).unwrap();
    let observed = agent
        .post_json(&format!("{path}/observe"), &json!({}))
        .await
        .unwrap();
    let _ = agent
        .post_json(
            &format!("{path}/input"),
            &json!({
                "observationId": observed["observationId"], "generation": session["generation"],
                "actions": [{"type": "type", "text": "x"}]
            }),
        )
        .await;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let state = agent.get_json(&path).await.unwrap();
        if state["state"] == "interrupted" {
            assert!(!state.to_string().contains(&second), "{state}");
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "{state}");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let changed = json!([{ "targetId": TARGET, "sha256": second, "confirmedSha256": first }]);
    assert_eq!(
        person.get_json(PENDING).await.unwrap()["certificates"],
        changed
    );

    // Neither trying again nor naming the new certificate gets the agent past it.
    person
        .post_json(&format!("{path}/close"), &json!({}))
        .await
        .unwrap();
    let refused = agent.post_json("/sessions/open", &open).await.unwrap_err();
    assert!(refused.contains("a different certificate"), "{refused}");
    let refused = agent
        .post_json("/sessions/open", &given(&second))
        .await
        .unwrap_err();
    assert!(refused.contains("INVALID_REQUEST"), "{refused}");
    let refused = person.post_json("/sessions/open", &open).await.unwrap_err();
    assert!(refused.contains(&second), "{refused}");
    person.post_json(CONFIRM, &confirm(&second)).await.unwrap();
    agent.post_json("/sessions/open", &open).await.unwrap();
    person
        .post_json(&format!("{path}/close"), &json!({}))
        .await
        .unwrap();

    // A fingerprint next to the password is the only one that this password goes to.
    write_credentials(
        &scratch,
        json!([{
            "targetId": TARGET, "user": "alice", "password": "test-password", "tlsFingerprint": first
        }]),
    );
    let refused = agent.post_json("/sessions/open", &open).await.unwrap_err();
    assert!(refused.contains("CERTIFICATE_MISMATCH"), "{refused}");
    let refused = agent
        .post_json("/sessions/open", &given(&second))
        .await
        .unwrap_err();
    assert!(refused.contains("INVALID_REQUEST"), "{refused}");
    fs::write(&presented, &first).unwrap();
    agent.post_json("/sessions/open", &open).await.unwrap();
    server.abort();

    // A store that cannot be read refuses the connection instead of trusting the server.
    fs::write(scratch.join("confirmed-certificates.json"), "{").unwrap();
    let (server, _, agent) = start().await;
    let refused = agent.post_json("/sessions/open", &open).await.unwrap_err();
    assert!(refused.contains("CERTIFICATE_STORE_ERROR"), "{refused}");
    server.abort();
    fs::remove_dir_all(scratch).unwrap();
}

/// A person opened a session with one fingerprint, then the operator put `second` into the
/// credentials file. Returns what the agent gets when it replaces the session while the
/// server presents `presented`.
fn replace_after_the_file_changed(
    first: &str,
    second: &str,
    presented: &str,
) -> Result<SessionSummary, DaemonError> {
    const TARGET: &str = "direct-rdp://127.0.0.1:3389";
    let scratch = std::env::temp_dir().join(format!("rdp-use-cert-{}", uuid::Uuid::new_v4()));
    let credentials = write_credentials(
        &scratch,
        json!([{
            "targetId": TARGET, "user": "alice", "password": "test-password", "tlsFingerprint": second
        }]),
    );
    let certificate = scratch.join("presented-certificate");
    fs::write(&certificate, first).unwrap();
    let mut config = DaemonConfig {
        recording_dir: scratch.join("recordings"),
        rdp_credentials_file: Some(credentials),
        ..DaemonConfig::default()
    };
    config.worker.binary = mock_worker_bin();
    config.worker.args = vec![
        "--backend".into(),
        "mock".into(),
        "--certificate-file".into(),
        certificate.clone().into(),
    ];
    let core = DaemonCore::new(config);

    let mut open = OpenSessionRequest::new(TARGET.parse().unwrap(), "alice".to_owned());
    open.tls_fingerprint = Some(first.to_owned());
    open.direct_auth = Some(DirectRdpAuth {
        username: "alice".to_owned(),
        password: "typed-in-the-viewer".to_owned(),
        domain: None,
    });
    core.open_session(open).unwrap();

    fs::write(&certificate, presented).unwrap();
    let mut replace = OpenSessionRequest::new(TARGET.parse().unwrap(), "alice".to_owned());
    replace.force = true;
    let result = core.open_session_as(replace, Caller::Agent);
    drop(core);
    let _ = fs::remove_dir_all(&scratch);
    result
}

#[test]
fn a_password_from_the_file_does_not_go_to_the_server_of_an_earlier_session() {
    let (first, second) = ("a1".repeat(32), "c3".repeat(32));
    let result = replace_after_the_file_changed(&first, &second, &first);
    assert!(
        matches!(result, Err(DaemonError::CertificateMismatch)),
        "{result:?}"
    );
}

#[test]
fn a_new_fingerprint_in_the_file_works_at_the_first_attempt() {
    let (first, second) = ("a1".repeat(32), "c3".repeat(32));
    let result = replace_after_the_file_changed(&first, &second, &second);
    assert!(
        matches!(&result, Ok(session) if session.generation == 2),
        "{result:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agent_is_told_once_whenever_what_it_can_do_changes() {
    const TARGET: &str = "direct-rdp://127.0.0.1:3389";
    let scratch = std::env::temp_dir().join(format!("rdp-use-mcp-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&scratch).unwrap();
    let companion = scratch.join("companion-is-running");

    let mut daemon_cfg = DaemonConfig {
        recording_dir: scratch.join("recordings"),
        rdp_credentials_file: Some(credentials_file(&scratch)),
        recovery_backoffs: vec![std::time::Duration::from_millis(20); 3],
        ..DaemonConfig::default()
    };
    daemon_cfg.worker.binary = mock_worker_bin();
    daemon_cfg.worker.args = vec![
        "--backend".into(),
        "mock".into(),
        "--crash-on-input".into(),
        "--companion-while-exists".into(),
        companion.clone().into(),
    ];
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server_handle = tokio::spawn(serve(
        listener,
        Arc::new(DaemonCore::new(daemon_cfg)),
        ServerConfig {
            token: Some("operator-token".to_owned()),
            agent: Some(AgentAccess {
                token: "agent-token".to_owned(),
                targets: None,
            }),
            viewer_dir: None,
        },
    ));
    let person = DaemonClient::new(url.clone(), "operator-token".to_owned()).unwrap();
    let agent = DaemonClient::new(url, "agent-token".to_owned()).unwrap();
    let (client_io, server_io) = tokio::io::duplex(4 * 1024 * 1024);
    let (server_read, server_write) = tokio::io::split(server_io);
    let mcp_task = tokio::spawn(run_mcp_loop(
        agent,
        BufReader::new(server_read),
        server_write,
    ));
    let (client_read, mut w) = tokio::io::split(client_io);
    let mut r = BufReader::new(client_read);
    let here = json!({ "targetId": TARGET });
    let takeover = format!(
        "/sessions/{}/takeover",
        percent_encoding::utf8_percent_encode(TARGET, percent_encoding::NON_ALPHANUMERIC)
    );

    // No companion yet: the agent hears it on opening, and not again when a tool fails.
    let opened = call_tool(
        &mut w,
        &mut r,
        1,
        "session_open",
        json!({"targetId": TARGET, "user": "alice", "tlsFingerprint": "a".repeat(64)}),
    )
    .await;
    assert!(state_note(&opened).is_some_and(|note| note.contains("companion is not running")));
    let failed = call_tool(&mut w, &mut r, 2, "terminal_list", here.clone()).await;
    assert_eq!(failed["isError"], true, "{failed}");
    assert_eq!(state_note(&failed), None, "{failed}");

    // It starts in the middle of the session; an unrelated call brings the news.
    fs::write(&companion, "").unwrap();
    let observed = call_tool(&mut w, &mut r, 3, "desktop_observe", here.clone()).await;
    let note = state_note(&observed).expect("the companion started");
    assert!(note.contains("companion is running"), "{note}");
    let listed = call_tool(&mut w, &mut r, 4, "terminal_list", here.clone()).await;
    assert_eq!(tool_json(&listed)["status"], "ok");
    assert_eq!(state_note(&listed), None, "{listed}");

    // A person takes over and later hands control back.
    let observed = tool_json(&observed);
    let input = json!({
        "targetId": TARGET, "observationId": observed["observationId"],
        "generation": observed["generation"], "actions": [{"type": "type", "text": "x"}]
    });
    person
        .post_json(&takeover, &json!({ "active": true }))
        .await
        .unwrap();
    let refused = call_tool(&mut w, &mut r, 5, "desktop_input", input.clone()).await;
    assert_eq!(refused["isError"], true, "{refused}");
    assert!(state_note(&refused).is_some_and(|note| note.contains("A person has taken over")));
    let refused = call_tool(&mut w, &mut r, 6, "desktop_input", input.clone()).await;
    assert_eq!(state_note(&refused), None, "{refused}");
    person
        .post_json(&takeover, &json!({ "active": false }))
        .await
        .unwrap();
    let listed = call_tool(&mut w, &mut r, 7, "terminal_list", here.clone()).await;
    assert!(state_note(&listed).is_some_and(|note| note.contains("handed control back")));

    // The connection drops and comes back by itself.
    let mut result = call_tool(&mut w, &mut r, 8, "desktop_input", input).await;
    let mut heard = String::new();
    for id in 9.. {
        heard.push_str(state_note(&result).unwrap_or_default());
        if heard.contains("session reconnected") {
            break;
        }
        assert!(id < 200, "never told about the reconnect: {heard}");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        result = call_tool(&mut w, &mut r, id, "trajectory_list", here.clone()).await;
    }
    assert_eq!(heard.matches("session reconnected").count(), 1, "{heard}");
    assert!(!heard.contains("companion"), "it never stopped: {heard}");

    // The companion goes away.
    fs::remove_file(&companion).unwrap();
    let read = call_tool(&mut w, &mut r, 200, "trajectory_list", here).await;
    assert!(state_note(&read).is_some_and(|note| note.contains("companion is not running")));

    drop(w);
    drop(r);
    mcp_task.await.unwrap().unwrap();
    server_handle.abort();
    let _ = fs::remove_dir_all(&scratch);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_cannot_choose_the_channel_of_a_guest_operation() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server_handle = tokio::spawn(serve(
        listener,
        Arc::new(DaemonCore::new(DaemonConfig::default())),
        ServerConfig {
            token: Some("operator-token".to_owned()),
            agent: None,
            viewer_dir: None,
        },
    ));
    let client = DaemonClient::new(url, "operator-token".to_owned()).unwrap();
    let refused = client
        .post_json(
            "/sessions/direct-rdp%3A%2F%2F127.0.0.1%3A3389/dvc",
            &json!({"channel": "RdpUse.Maintenance.v1", "op": {"type": "terminal_list"}}),
        )
        .await
        .unwrap_err();
    assert!(refused.contains("unknown field `channel`"), "{refused}");
    server_handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_stdio_clipboard_and_retained_command_tools() {
    const TARGET: &str = "direct-rdp://127.0.0.1:3389";
    const CLIPBOARD_TEXT: &str = "mcp clipboard payload \u{2713}";

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let token = "mcp-test-token-67890".to_owned();
    let scratch = std::env::temp_dir().join(format!("rdp-use-mcp-{}", uuid::Uuid::new_v4()));

    let mut daemon_cfg = DaemonConfig {
        rdp_credentials_file: Some(credentials_file(&scratch)),
        ..DaemonConfig::default()
    };
    daemon_cfg.worker.binary = mock_worker_bin();
    daemon_cfg.worker.args = vec!["--backend".into(), "mock".into()];
    daemon_cfg.vault_path = None;

    let server_handle = tokio::spawn(serve(
        listener,
        Arc::new(DaemonCore::new(daemon_cfg)),
        ServerConfig {
            token: Some(token.clone()),
            agent: None,
            viewer_dir: None,
        },
    ));
    let client = DaemonClient::new(format!("http://{addr}"), token).unwrap();
    let (client_io, server_io) = tokio::io::duplex(256 * 1024);
    let (server_read, server_write) = tokio::io::split(server_io);
    let mcp_task = tokio::spawn(run_mcp_loop(
        client,
        BufReader::new(server_read),
        server_write,
    ));
    let (client_read, mut w) = tokio::io::split(client_io);
    let mut r = BufReader::new(client_read);

    let init = rpc(
        &mut w,
        &mut r,
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
    )
    .await;
    assert_eq!(init["result"]["serverInfo"]["name"], "rdp-use");

    let tools = rpc(
        &mut w,
        &mut r,
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
    )
    .await;
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    for expected in [
        "clipboard_read",
        "clipboard_write",
        "command_run",
        "command_read",
        "command_stdin",
        "command_cancel",
        "window_list",
        "window_state",
        "window_activate",
        "terminal_create",
        "terminal_list",
        "terminal_control",
        "terminal_read",
        "terminal_input",
        "terminal_resize",
        "terminal_close",
        "file_read",
        "file_list",
        "file_write",
        "recording_list",
        "recording_read",
        "recording_frame",
        "project_list",
        "box_list",
        "pool_list",
        "box_create",
        "box_power",
    ] {
        assert!(
            names.contains(&expected),
            "tools/list is missing {expected}"
        );
    }

    let open = call_tool(
        &mut w,
        &mut r,
        3,
        "session_open",
        json!({"targetId":TARGET,"user":"alice","width":640,"height":480,"clipboard":true}),
    )
    .await;
    assert_eq!(tool_json(&open)["generation"], 1);

    let written = call_tool(
        &mut w,
        &mut r,
        4,
        "clipboard_write",
        json!({"targetId":TARGET,"text":CLIPBOARD_TEXT}),
    )
    .await;
    let written = tool_json(&written);
    assert_eq!(written["announced"], true);
    assert_eq!(written["bytes"], CLIPBOARD_TEXT.len());
    let read = call_tool(
        &mut w,
        &mut r,
        5,
        "clipboard_read",
        json!({"targetId":TARGET}),
    )
    .await;
    assert_eq!(tool_json(&read)["text"], CLIPBOARD_TEXT);

    #[cfg(unix)]
    {
        let run_args = json!({
            "targetId":TARGET,
            "requestId":"mcp-run-1",
            "executable":"sh",
            "args":["-c","printf mcp-command-out; printf mcp-command-err >&2"],
            "elevation":"limited",
            "waitMs":50
        });
        let started = call_tool(&mut w, &mut r, 6, "command_run", run_args.clone()).await;
        let run_id = tool_json(&started)["result"]["runId"]
            .as_str()
            .unwrap()
            .to_owned();
        let retried = call_tool(&mut w, &mut r, 7, "command_run", run_args).await;
        assert_eq!(
            tool_json(&retried)["result"]["runId"],
            run_id.as_str(),
            "an exact command_run retry must recover the original run"
        );

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut id = 8;
        let finished = loop {
            let read = call_tool(
                &mut w,
                &mut r,
                id,
                "command_read",
                json!({"targetId":TARGET,"runId":run_id,"cursor":0}),
            )
            .await;
            id += 1;
            let snapshot = tool_json(&read)["result"].clone();
            if snapshot["running"] == false && snapshot["outputComplete"] == true {
                break snapshot;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "command did not finish: {snapshot}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        };
        assert_eq!(finished["exitCode"], 0);
        assert_eq!(finished["stdout"], "mcp-command-out");
        assert_eq!(finished["stderr"], "mcp-command-err");

        let missing = call_tool(
            &mut w,
            &mut r,
            1_000,
            "command_read",
            json!({"targetId":TARGET,"runId":"run-unknown","cursor":0}),
        )
        .await;
        assert_eq!(
            missing["isError"], true,
            "unknown run must be an error: {missing}"
        );
    }

    let conflict = call_tool(
        &mut w,
        &mut r,
        1_001,
        "session_open",
        json!({"targetId":TARGET,"user":"alice","width":640,"height":480,"clipboard":false,"force":true}),
    )
    .await;
    assert_eq!(
        conflict["isError"], true,
        "changing clipboard preference on active same-user session must fail explicitly: {conflict}"
    );
    assert!(
        conflict["content"][0]["text"]
            .as_str()
            .is_some_and(|text| text.contains("PREFERENCE_CONFLICT")),
        "expected PREFERENCE_CONFLICT: {conflict}"
    );

    let close_first = call_tool(
        &mut w,
        &mut r,
        10_011,
        "session_close",
        json!({"targetId":TARGET}),
    )
    .await;
    assert!(
        close_first.get("isError").is_none(),
        "close before reopen failed: {close_first}"
    );

    let reopened = call_tool(
        &mut w,
        &mut r,
        10_012,
        "session_open",
        json!({"targetId":TARGET,"user":"alice","width":640,"height":480,"clipboard":false}),
    )
    .await;
    assert_eq!(tool_json(&reopened)["generation"], 2);

    for (id, name, args) in [
        (1_002, "clipboard_read", json!({"targetId":TARGET})),
        (
            1_003,
            "clipboard_write",
            json!({"targetId":TARGET,"text":CLIPBOARD_TEXT}),
        ),
    ] {
        let refused = call_tool(&mut w, &mut r, id, name, args).await;
        assert_eq!(refused["isError"], true, "{name} must fail: {refused}");
        assert!(
            refused["content"][0]["text"]
                .as_str()
                .is_some_and(|text| text.contains("CLIPBOARD_DISABLED")),
            "{name} must report CLIPBOARD_DISABLED: {refused}"
        );
    }

    let sessions = call_tool(&mut w, &mut r, 1_004, "session_list", json!({})).await;
    let sessions = tool_json(&sessions);
    assert_eq!(sessions["sessions"][0]["state"], "connected");
    assert_eq!(sessions["sessions"][0]["generation"], 2);
    let observed = call_tool(
        &mut w,
        &mut r,
        1_005,
        "desktop_observe",
        json!({"targetId":TARGET}),
    )
    .await;
    let observed = tool_json(&observed);
    assert_eq!(
        observed["generation"], 2,
        "a disabled clipboard must not interrupt the session: {observed}"
    );
    assert_eq!(observed["width"], 640, "unexpected geometry: {observed}");
    assert_eq!(observed["height"], 480, "unexpected geometry: {observed}");

    let close = call_tool(
        &mut w,
        &mut r,
        1_006,
        "session_close",
        json!({"targetId":TARGET}),
    )
    .await;
    assert_eq!(tool_json(&close)["closed"], true, "close failed");

    drop(w);
    drop(r);
    mcp_task.await.unwrap().unwrap();
    server_handle.abort();
    let _ = fs::remove_dir_all(&scratch);
}
