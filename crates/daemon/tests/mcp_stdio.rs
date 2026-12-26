use std::{path::PathBuf, sync::Arc};

use rdp_use_daemon::{
    DaemonConfig, DaemonCore,
    mcp::{DaemonClient, run_mcp_loop},
    server::{ServerConfig, serve},
};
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

    let mut daemon_cfg = DaemonConfig::default();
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
async fn mcp_stdio_clipboard_and_retained_command_tools() {
    const TARGET: &str = "direct-rdp://127.0.0.1:3389";
    const CLIPBOARD_TEXT: &str = "mcp clipboard payload \u{2713}";

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let token = "mcp-test-token-67890".to_owned();

    let mut daemon_cfg = DaemonConfig::default();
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
        "port_forward_open",
        "port_forward_list",
        "port_forward_close",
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
}
