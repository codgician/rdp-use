use std::{
    collections::HashMap,
    env, fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use rdp_use_protocol::{SessionState, SessionSummary};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::Caller;

const PROTOCOL_VERSION: &str = "2025-03-26";
const SERVER_NAME: &str = "rdp-use";
const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Events `recording_read` returns when the caller sets no `limit`.
const RECORDING_PAGE: u64 = 100;

/// Lets local clients find the daemon. The person and the agent get different
/// tokens, because the token is how the daemon tells them apart.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonStateFile {
    pub url: String,
    pub operator_token: String,
    pub agent_token: String,
    pub pid: u32,
}

impl DaemonStateFile {
    fn into_token(self, caller: Caller) -> String {
        match caller {
            Caller::LocalOperator => self.operator_token,
            Caller::Agent => self.agent_token,
        }
    }
}

/// The environment variable that carries this caller's token.
fn token_variable(caller: Caller) -> &'static str {
    match caller {
        Caller::LocalOperator => "RDP_USE_TOKEN",
        Caller::Agent => "RDP_USE_AGENT_TOKEN",
    }
}

#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// Whom this client acts for.
    pub caller: Caller,
    pub daemon_url: Option<String>,
    pub token: Option<String>,
    pub state_dir: PathBuf,
    pub autostart: bool,
    /// The `rdp-use` binary to autostart; `None` when this process is `rdp-use` itself.
    pub daemon_bin: Option<PathBuf>,
}

impl ClientConfig {
    pub fn from_env(caller: Caller) -> Self {
        let variable = |name| env::var(name).ok().filter(|value| !value.is_empty());
        Self {
            caller,
            daemon_url: variable("RDP_USE_DAEMON_URL"),
            token: variable(token_variable(caller)),
            state_dir: default_state_dir(),
            autostart: true,
            daemon_bin: None,
        }
    }
}

pub fn default_state_dir() -> PathBuf {
    if let Some(dir) = env::var_os("RDP_USE_STATE_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir);
    }
    #[cfg(windows)]
    if let Some(local) = env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
        return PathBuf::from(local).join("rdp-use");
    }
    if let Some(home) = env::var_os("HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(home).join(".local/share/rdp-use");
    }
    env::temp_dir().join("rdp-use")
}

pub fn state_file_path(state_dir: &Path) -> PathBuf {
    state_dir.join("daemon.json")
}

pub fn write_daemon_state(state_dir: &Path, state: &DaemonStateFile) -> io::Result<()> {
    fs::create_dir_all(state_dir)?;
    let path = state_file_path(state_dir);
    let data = serde_json::to_vec_pretty(state)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    let tmp = state_dir.join(format!("daemon.{}.tmp", std::process::id()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true).mode(0o600);
        let mut file = opts.open(&tmp)?;
        io::Write::write_all(&mut file, &data)?;
    }
    #[cfg(not(unix))]
    {
        fs::write(&tmp, &data)?;
    }
    fs::rename(&tmp, &path)?;
    Ok(())
}

pub fn read_daemon_state(state_dir: &Path) -> Option<DaemonStateFile> {
    let raw = fs::read_to_string(state_file_path(state_dir)).ok()?;
    serde_json::from_str(&raw).ok()
}

pub struct DaemonClient {
    http: Client,
    base_url: String,
    token: String,
}

impl DaemonClient {
    pub fn new(base_url: String, token: String) -> Result<Self, String> {
        let http = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(120))
            .build()
            .map_err(|e| format!("failed to build HTTP client: {e}"))?;
        Ok(Self {
            http,
            base_url: base_url.trim_end_matches('/').to_owned(),
            token,
        })
    }

    pub async fn connect_or_start(config: &ClientConfig) -> Result<Self, String> {
        let token_for = |state: DaemonStateFile| {
            config
                .token
                .clone()
                .unwrap_or_else(|| state.into_token(config.caller))
        };
        let probe_http = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()
            .map_err(|e| format!("failed to build probe client: {e}"))?;

        if let Some(url) = &config.daemon_url {
            let token = config
                .token
                .clone()
                .or_else(|| read_daemon_state(&config.state_dir).map(token_for))
                .ok_or_else(|| {
                    format!(
                        "missing daemon bearer token (pass --token or set {})",
                        token_variable(config.caller)
                    )
                })?;
            let client = Self::new(url.clone(), token)?;
            client.ping(&probe_http).await?;
            return Ok(client);
        }

        if let Some(saved) = read_daemon_state(&config.state_dir) {
            let client = Self::new(saved.url.clone(), token_for(saved))?;
            if client.ping(&probe_http).await.is_ok() {
                return Ok(client);
            }
        }

        if !config.autostart {
            return Err(
                "local rdp-use daemon is not running (run `rdp-use daemon` or omit --no-autostart)"
                    .to_owned(),
            );
        }

        let exe = match &config.daemon_bin {
            Some(path) => path.clone(),
            None => env::current_exe().map_err(|e| format!("cannot locate rdp-use binary: {e}"))?,
        };
        let mut cmd = Command::new(exe);
        cmd.arg("daemon")
            .arg("--listen")
            .arg("127.0.0.1:0")
            .env("RDP_USE_STATE_DIR", &config.state_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(token) = &config.token {
            cmd.env(token_variable(config.caller), token);
        }
        cmd.spawn()
            .map_err(|e| format!("failed to auto-start rdp-use daemon: {e}"))?;

        let deadline = Instant::now() + Duration::from_secs(6);
        while Instant::now() < deadline {
            if let Some(saved) = read_daemon_state(&config.state_dir) {
                let client = Self::new(saved.url.clone(), token_for(saved))?;
                if client.ping(&probe_http).await.is_ok() {
                    return Ok(client);
                }
            }
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
        Err("timed out waiting for auto-started rdp-use daemon to become ready".to_owned())
    }

    async fn ping(&self, probe: &Client) -> Result<(), String> {
        let resp = probe
            .get(format!("{}/api/v1/sessions", self.base_url))
            .bearer_auth(&self.token)
            .send()
            .await
            .map_err(|e| format!("daemon unreachable at {}: {e}", self.base_url))?;
        if resp.status().is_success() {
            Ok(())
        } else {
            Err(format!("daemon rejected probe with HTTP {}", resp.status()))
        }
    }

    pub async fn get_json(&self, path: &str) -> Result<Value, String> {
        let resp = self
            .http
            .get(format!("{}/api/v1{path}", self.base_url))
            .bearer_auth(&self.token)
            .send()
            .await
            .map_err(|e| format!("daemon request failed: {e}"))?;
        decode_response(resp).await
    }

    pub async fn post_json(&self, path: &str, body: &Value) -> Result<Value, String> {
        let resp = self
            .http
            .post(format!("{}/api/v1{path}", self.base_url))
            .bearer_auth(&self.token)
            .json(body)
            .send()
            .await
            .map_err(|e| format!("daemon request failed: {e}"))?;
        decode_response(resp).await
    }

    pub async fn get_bytes(&self, path: &str) -> Result<Vec<u8>, String> {
        let resp = self
            .http
            .get(format!("{}/api/v1{path}", self.base_url))
            .bearer_auth(&self.token)
            .send()
            .await
            .map_err(|e| format!("daemon request failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(decode_response(resp)
                .await
                .map_or_else(|e| e, |v| v.to_string()));
        }
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| format!("failed reading daemon response: {e}"))?;
        Ok(bytes.into())
    }
}

async fn decode_response(resp: reqwest::Response) -> Result<Value, String> {
    let status = resp.status();
    let text = resp
        .text()
        .await
        .map_err(|e| format!("failed reading daemon response: {e}"))?;
    let parsed: Value = serde_json::from_str(&text).unwrap_or_else(|_| json!({ "raw": text }));
    if status.is_success() {
        Ok(parsed)
    } else {
        Err(serde_json::to_string(&parsed).unwrap_or(text))
    }
}

#[derive(Deserialize)]
struct JsonRpcRequest {
    #[allow(dead_code)]
    jsonrpc: Option<String>,
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Value,
}

/// What the agent was last told about a session. It starts from what the tool
/// descriptions assume, so the agent hears only about differences.
/// @compass agent-learns-state-from-results
struct ToldState {
    generation: Option<u64>,
    connected: bool,
    human_takeover: bool,
    companion_ready: bool,
}

impl Default for ToldState {
    fn default() -> Self {
        Self {
            generation: None,
            connected: true,
            human_takeover: false,
            companion_ready: true,
        }
    }
}

impl ToldState {
    /// Moves on to `now` and returns what the agent has to hear about the difference.
    fn update(&mut self, now: &SessionSummary) -> Vec<&'static str> {
        let mut changes = Vec::new();
        let connected = now.state == SessionState::Connected;
        let replaced = self.generation.is_some_and(|told| told != now.generation);
        if connected && (replaced || !self.connected) {
            changes.push(
                "The session reconnected. Earlier observations no longer apply, so observe the desktop again.",
            );
        } else if !connected && self.connected {
            changes.push(
                "The session is not connected. `session_list` shows whether it is reconnecting.",
            );
        }
        self.connected = connected;
        if now.human_takeover != self.human_takeover {
            self.human_takeover = now.human_takeover;
            changes.push(if now.human_takeover {
                "A person has taken over. Your mouse, keyboard, clipboard, and window actions, and closing the session, are refused until they hand control back. Everything else keeps working."
            } else {
                "The person has handed control back. Your mouse, keyboard, clipboard, and window actions work again. The desktop may have changed, so observe it before you act."
            });
        }
        // Without a connection nothing is known about the companion.
        if connected {
            self.generation = Some(now.generation);
            let ready = now.companion_status == "ready";
            if ready != self.companion_ready {
                self.companion_ready = ready;
                changes.push(if ready {
                    "The guest companion is running. Command, file, terminal, and window tools work."
                } else {
                    "The guest companion is not running, so command, file, terminal, and window tools do not work. Observing and controlling the desktop does not need it."
                });
            }
        }
        changes
    }
}

/// Adds to `result` whatever changed about `target` since the agent last heard.
async fn report_state_changes(
    client: &DaemonClient,
    told: &mut HashMap<String, ToldState>,
    target: String,
    result: &mut Value,
) {
    let summary = client
        .get_json(&format!("/sessions/{}", encode_target(&target)))
        .await
        .ok()
        .and_then(|summary| serde_json::from_value::<SessionSummary>(summary).ok());
    // Keep what the agent was told: it must still hear about a change it missed here.
    let Some(summary) = summary else {
        return;
    };
    let changes = told.entry(target).or_default().update(&summary);
    if let (false, Some(content)) = (changes.is_empty(), result["content"].as_array_mut()) {
        let text = format!(
            "Session state changed on {}:\n- {}",
            summary.target_id.as_str(),
            changes.join("\n- ")
        );
        content.push(json!({ "type": "text", "text": text }));
    }
}

pub async fn run_stdio_server(client: DaemonClient) -> io::Result<()> {
    let stdin = tokio::io::stdin();
    let stdout = tokio::io::stdout();
    run_mcp_loop(client, BufReader::new(stdin), stdout).await
}

pub async fn run_mcp_loop<R, W>(
    client: DaemonClient,
    mut reader: R,
    mut writer: W,
) -> io::Result<()>
where
    R: AsyncBufReadExt + Unpin,
    W: AsyncWriteExt + Unpin,
{
    let mut line = String::new();
    let mut told = HashMap::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: JsonRpcRequest = match serde_json::from_str(trimmed) {
            Ok(req) => req,
            Err(err) => {
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": Value::Null,
                        "error": { "code": -32700, "message": format!("parse error: {err}") }
                    }),
                )
                .await?;
                continue;
            }
        };

        // JSON-RPC notifications (no `id`) must not receive a response.
        let Some(id) = req.id else {
            continue;
        };

        let response = match req.method.as_str() {
            "initialize" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": SERVER_NAME, "version": SERVER_VERSION }
                }
            }),
            "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
            "tools/list" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "tools": tool_definitions() }
            }),
            "tools/call" => {
                let name = req
                    .params
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let arguments = req
                    .params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let target = arguments["targetId"].as_str().map(str::to_owned);
                let mut result = dispatch_tool(&client, name, arguments).await;
                if let Some(target) = target {
                    if name == "session_open" {
                        told.remove(&target);
                    }
                    report_state_changes(&client, &mut told, target, &mut result).await;
                }
                json!({ "jsonrpc": "2.0", "id": id, "result": result })
            }
            other => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": format!("method not found: {other}") }
            }),
        };
        write_json_line(&mut writer, &response).await?;
    }
    Ok(())
}

async fn write_json_line<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    value: &Value,
) -> io::Result<()> {
    let mut bytes =
        serde_json::to_vec(value).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    bytes.push(b'\n');
    writer.write_all(&bytes).await?;
    writer.flush().await
}

fn encode_target(target_id: &str) -> String {
    percent_encoding::utf8_percent_encode(target_id, percent_encoding::NON_ALPHANUMERIC).to_string()
}

fn tool_error(message: impl Into<String>) -> Value {
    json!({
        "isError": true,
        "content": [{ "type": "text", "text": message.into() }]
    })
}

fn tool_text(value: &Value) -> Value {
    let text = serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string());
    json!({
        "content": [{ "type": "text", "text": text }]
    })
}

/// The daemon takes credentials as one `directAuth` object; the tool takes them flat,
/// with the sign-in name given once as `user`.
fn session_open_body(mut args: Value) -> Result<Value, &'static str> {
    let body = args
        .as_object_mut()
        .ok_or("session_open arguments must be an object")?;
    let domain = body.remove("domain");
    let Some(password) = body.remove("password") else {
        return if domain.is_some() {
            Err("domain needs a password")
        } else {
            Ok(args)
        };
    };
    let mut auth = json!({ "username": body.get("user"), "password": password });
    if let Some(domain) = domain {
        auth["domain"] = domain;
    }
    body.insert("directAuth".to_owned(), auth);
    Ok(args)
}

async fn dispatch_tool(client: &DaemonClient, name: &str, args: Value) -> Value {
    match name {
        "session_list" => match client.get_json("/sessions").await {
            Ok(v) => tool_text(&v),
            Err(e) => tool_error(e),
        },
        "session_open" => {
            let body = match session_open_body(args) {
                Ok(body) => body,
                Err(e) => return tool_error(e),
            };
            match client.post_json("/sessions/open", &body).await {
                Ok(v) => tool_text(&v),
                Err(e) => tool_error(e),
            }
        }
        "session_close" => {
            let Some(target) = args.get("targetId").and_then(Value::as_str) else {
                return tool_error("missing required argument: targetId");
            };
            match client
                .post_json(
                    &format!("/sessions/{}/close", encode_target(target)),
                    &json!({}),
                )
                .await
            {
                Ok(v) => tool_text(&v),
                Err(e) => tool_error(e),
            }
        }
        "desktop_observe" => {
            let Some(target) = args.get("targetId").and_then(Value::as_str) else {
                return tool_error("missing required argument: targetId");
            };
            let mut body = args.clone();
            if let Some(obj) = body.as_object_mut() {
                obj.remove("targetId");
            }
            match client
                .post_json(
                    &format!("/sessions/{}/observe", encode_target(target)),
                    &body,
                )
                .await
            {
                Ok(mut v) => {
                    let png = v
                        .as_object_mut()
                        .and_then(|obj| obj.remove("pngBase64"))
                        .and_then(|val| val.as_str().map(str::to_owned));
                    let mut content = vec![json!({
                        "type": "text",
                        "text": serde_json::to_string_pretty(&v).unwrap_or_else(|_| v.to_string())
                    })];
                    if let Some(data) = png.filter(|s| !s.is_empty()) {
                        content.push(json!({
                            "type": "image",
                            "mimeType": "image/png",
                            "data": data
                        }));
                    }
                    json!({ "content": content })
                }
                Err(e) => tool_error(e),
            }
        }
        "desktop_input" => {
            let Some(target) = args.get("targetId").and_then(Value::as_str) else {
                return tool_error("missing required argument: targetId");
            };
            let mut body = args.clone();
            if let Some(obj) = body.as_object_mut() {
                obj.remove("targetId");
            }
            match client
                .post_json(&format!("/sessions/{}/input", encode_target(target)), &body)
                .await
            {
                Ok(v) => tool_text(&v),
                Err(e) => tool_error(e),
            }
        }
        "trajectory_list" => {
            let Some(target) = args.get("targetId").and_then(Value::as_str) else {
                return tool_error("missing required argument: targetId");
            };
            match client
                .get_json(&format!("/sessions/{}/trajectory", encode_target(target)))
                .await
            {
                Ok(v) => tool_text(&v),
                Err(e) => tool_error(e),
            }
        }
        "recording_list" => match client.get_json("/recordings").await {
            Ok(v) => tool_text(&v),
            Err(e) => tool_error(e),
        },
        "recording_read" => {
            let Some(id) = args.get("recordingId").and_then(Value::as_str) else {
                return tool_error("missing required argument: recordingId");
            };
            let after = args.get("afterSeq").and_then(Value::as_u64).unwrap_or(0);
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(RECORDING_PAGE);
            match client
                .get_json(&format!(
                    "/recordings/{}/events?afterSeq={after}&limit={limit}",
                    encode_target(id)
                ))
                .await
            {
                Ok(v) => tool_text(&v),
                Err(e) => tool_error(e),
            }
        }
        "recording_frame" => {
            let Some((id, frame)) = args
                .get("frameRef")
                .and_then(Value::as_str)
                .and_then(|frame_ref| frame_ref.split_once('/'))
            else {
                return tool_error("frameRef must be the value of a recorded event's frameRef");
            };
            match client
                .get_bytes(&format!(
                    "/recordings/{}/frames/{}",
                    encode_target(id),
                    encode_target(frame)
                ))
                .await
            {
                Ok(png) => json!({
                    "content": [{
                        "type": "image",
                        "mimeType": "image/png",
                        "data": STANDARD.encode(png)
                    }]
                }),
                Err(e) => tool_error(e),
            }
        }
        "auth_status" => match client.get_json("/auth/status").await {
            Ok(v) => tool_text(&v),
            Err(e) => tool_error(e),
        },
        "companion_bootstrap_stage" => match client.get_json("/companion/bootstrap-stage").await {
            Ok(v) => tool_text(&v),
            Err(e) => tool_error(e),
        },
        "companion_update_status" => call_dvc(client, args, "update_status").await,
        "companion_update_activate" => call_dvc(client, args, "update_activate").await,
        "guest_info" | "window_list" | "window_activate" | "window_state" | "command_run"
        | "command_read" | "command_stdin" | "command_cancel" | "terminal_create"
        | "terminal_list" | "terminal_read" | "terminal_control" | "terminal_input"
        | "terminal_resize" | "terminal_close" | "file_read" | "file_list" | "file_write" => {
            call_dvc(client, args, name).await
        }
        "clipboard_read" => {
            let Some(target) = args.get("targetId").and_then(Value::as_str) else {
                return tool_error("missing required argument: targetId");
            };
            match client
                .get_json(&format!("/sessions/{}/clipboard", encode_target(target)))
                .await
            {
                Ok(v) => tool_text(&v),
                Err(e) => tool_error(e),
            }
        }
        "clipboard_write" => {
            let Some(target) = args.get("targetId").and_then(Value::as_str) else {
                return tool_error("missing required argument: targetId");
            };
            let Some(text) = args.get("text").and_then(Value::as_str) else {
                return tool_error("missing required argument: text");
            };
            match client
                .post_json(
                    &format!("/sessions/{}/clipboard", encode_target(target)),
                    &json!({ "text": text }),
                )
                .await
            {
                Ok(v) => tool_text(&v),
                Err(e) => tool_error(e),
            }
        }
        "project_list" => match client.get_json("/devbox/projects").await {
            Ok(v) => tool_text(&v),
            Err(e) => tool_error(e),
        },
        "box_list" => match client.post_json("/devbox/list", &args).await {
            Ok(v) => tool_text(&v),
            Err(e) => tool_error(e),
        },
        "pool_list" => match client.post_json("/devbox/pools", &args).await {
            Ok(v) => tool_text(&v),
            Err(e) => tool_error(e),
        },
        "box_create" => match client.post_json("/devbox/create", &args).await {
            Ok(v) => tool_text(&v),
            Err(e) => tool_error(e),
        },
        "box_power" => match client.post_json("/devbox/power", &args).await {
            Ok(v) => tool_text(&v),
            Err(e) => tool_error(e),
        },
        other => tool_error(format!("unknown tool: {other}")),
    }
}

/// Sends a tool call to the guest as the companion operation `op_type`. The other
/// arguments pass through unchanged; the daemon decides where the operation runs.
async fn call_dvc(client: &DaemonClient, mut args: Value, op_type: &str) -> Value {
    let Some(op) = args.as_object_mut() else {
        return tool_error("missing required argument: targetId");
    };
    let Some(Value::String(target)) = op.remove("targetId") else {
        return tool_error("missing required argument: targetId");
    };
    let request_id = op.remove("requestId").filter(Value::is_string);
    op.insert("type".to_owned(), json!(op_type));
    let mut body = json!({ "op": args });
    if let Some(id) = request_id {
        body["requestId"] = id;
    }
    match client
        .post_json(&format!("/sessions/{}/dvc", encode_target(&target)), &body)
        .await
    {
        Ok(v) => {
            if v.get("status").and_then(Value::as_str) == Some("error") {
                tool_error(serde_json::to_string_pretty(&v).unwrap_or_else(|_| v.to_string()))
            } else {
                tool_text(&v)
            }
        }
        Err(e) => tool_error(e),
    }
}
fn tool_definitions() -> Value {
    let mut tools = Vec::new();
    let groups = [
        json!([
            {
                "name": "session_list",
                "description": "List all active RDP sessions managed by the local rdp-use daemon. `humanTakeover` is true while a person is in control: your mouse, keyboard, clipboard, and window actions are then refused, while commands, files, and terminals keep working. `recording` says whether everything (`full`) or only metadata is recorded. You need not poll this: when something changes what you can do in a session, the next result for that session ends with a note about it.",
                "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
            },
            {
                "name": "session_open",
            "description": "Open an RDP session to a direct-rdp:// or avd-devbox:// target. A direct-rdp:// target needs password. The first time a server presents a self-signed certificate, this fails with CERTIFICATE_UNCONFIRMED until a person confirms it; ask them to, then try again. Refuses with SESSION_CONFLICT if another user is active unless force: true is passed after owner confirmation.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "targetId": { "type": "string", "description": "direct-rdp://host:port or avd-devbox://name, with the name from box_list." },
                    "user": { "type": "string", "description": "Name to sign in with." },
                    "force": { "type": "boolean" },
                    "width": { "type": "integer", "minimum": 320, "maximum": 7680 },
                    "height": { "type": "integer", "minimum": 200, "maximum": 4320 },
                    "tlsFingerprint": { "type": "string", "description": "SHA-256 fingerprint of the only server certificate to accept, as 64 hex digits, optionally with colons or a sha256: prefix. Usually left out. Use only one the operator gave you, never one read from the server." },
                    "password": { "type": "string", "description": "Password for direct-rdp:// targets. Kept in memory only and never recorded." },
                    "domain": { "type": "string", "description": "Windows domain for direct-rdp:// targets, given together with password." },
                    "clipboard": { "type": "boolean", "description": "Enable RDP text clipboard redirection (default true)." },
                    "reducedEffects": { "type": "boolean" }
                },
                "required": ["targetId", "user"],
                "additionalProperties": false
            }
        },
        {
            "name": "session_close",
            "description": "Close an active RDP session by canonical targetId.",
            "inputSchema": {
                "type": "object",
                "properties": { "targetId": { "type": "string" } },
                "required": ["targetId"]
            }
        },
        {
            "name": "desktop_observe",
            "description": "Capture the remote desktop (full frame, cropped region, or dirty-rect delta since a prior observationId). Returns observation metadata and a PNG image block when changed.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "targetId": { "type": "string" },
                    "since": { "type": "string" },
                    "settleMs": { "type": "integer", "minimum": 0, "maximum": 10000 },
                    "region": {
                        "type": "object",
                        "properties": {
                            "x": { "type": "integer", "minimum": 0 },
                            "y": { "type": "integer", "minimum": 0 },
                            "width": { "type": "integer", "minimum": 1 },
                            "height": { "type": "integer", "minimum": 1 }
                        },
                        "required": ["x", "y", "width", "height"]
                    }
                },
                "required": ["targetId"]
            }
        },
        {
            "name": "desktop_input",
            "description": "Send an ordered batch of desktop input actions (click, double_click, drag, scroll, key, type, wait) bound to the latest observationId and session generation.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "targetId": { "type": "string" },
                    "observationId": { "type": "string" },
                    "generation": { "type": "integer", "minimum": 1 },
                    "actions": { "type": "array", "items": { "type": "object" } }
                },
                "required": ["targetId", "observationId", "generation", "actions"]
            }
        },
        {
            "name": "trajectory_list",
            "description": "List the events recorded for a session since this daemon started, and who caused each one (`agent` or `local-operator`).",
            "inputSchema": {
                "type": "object",
                "properties": { "targetId": { "type": "string" } },
                "required": ["targetId"]
            }
        },
        {
            "name": "recording_list",
            "description": "List recordings on this machine, newest first, including those from before the daemon restarted.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        },
        {
            "name": "recording_read",
            "description": "Read a recording's events in order. When `more` is true, continue with afterSeq set to the last seq returned. A full recording includes typed text, clipboard, commands, output, and frameRef values; a metadata recording does not.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "recordingId": { "type": "string" },
                    "afterSeq": { "type": "integer", "minimum": 0 },
                    "limit": { "type": "integer", "minimum": 1, "description": "Default 100." }
                },
                "required": ["recordingId"],
                "additionalProperties": false
            }
        },
        {
            "name": "recording_frame",
            "description": "Return the desktop screenshot behind a recorded event's frameRef. For desktop_input it shows the desktop just before the input.",
            "inputSchema": {
                "type": "object",
                "properties": { "frameRef": { "type": "string" } },
                "required": ["frameRef"],
                "additionalProperties": false
            }
        },
        {
            "name": "auth_status",
            "description": "Check AVD rolling refresh token vault status (hasRefreshToken, tenantId, amr, phishingResistant).",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        },
        {
            "name": "guest_info",
            "description": "Probe connected guest OS, architecture, companion version, and elevation/PRT availability via the maintenance DVC.",
            "inputSchema": {
                "type": "object",
                "properties": { "targetId": { "type": "string" } },
                "required": ["targetId"]
            }
        },
        {
            "name": "companion_update_status",
            "description": "Query companion version, busy state, and release-drive readiness via the maintenance DVC.",
            "inputSchema": {
                "type": "object",
                "properties": { "targetId": { "type": "string" } },
                "required": ["targetId"]
            }
        },
        {
            "name": "companion_bootstrap_stage",
            "description": "Inspect the bundled read-only RDP release drive (\\\\tsclient\\RdpUseRelease) metadata, SHA-256 digest, and elevated PowerShell install command without modifying the guest.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        },
        {
            "name": "companion_update_activate",
            "description": "Activate a verified companion release from the read-only RDP release drive using exact SHA-256 and byte size (requires an idle companion; rolls back on failed handoff).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "targetId": { "type": "string" },
                    "requestId": { "type": "string" },
                    "expectedSha256": { "type": "string" },
                    "expectedBytes": { "type": "integer", "minimum": 1 }
                },
                "required": ["targetId", "expectedSha256", "expectedBytes"]
            }
        },
        {
            "name": "window_list",
            "description": "List visible Windows guest top-level windows with titles, process names, bounds, and foreground state via the control DVC. Supports combined title/process filters and bounded waitMs.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "targetId": { "type": "string" },
                    "titleContains": { "type": "string" },
                    "processName": { "type": "string" },
                    "waitMs": { "type": "integer", "minimum": 0, "maximum": 10000 }
                },
                "required": ["targetId"]
            }
        },
        {
            "name": "window_state",
            "description": "Read guest desktop state (interactive/secure_desktop/screensaver/unavailable), cursor, keyboard layout, IME conversion mode, foreground window, and a bounded read-only UI Automation snapshot with password values suppressed.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "targetId": { "type": "string" },
                    "windowRef": { "type": "string" },
                    "query": { "type": "string" },
                    "interactiveOnly": { "type": "boolean" },
                    "compact": { "type": "boolean" }
                },
                "required": ["targetId"]
            }
        },
        {
            "name": "window_activate",
            "description": "Request foreground focus for a Windows guest window by HWND/windowRef and verify within a bounded wait that the exact target became foreground.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "targetId": { "type": "string" },
                    "windowRef": { "type": "string" }
                },
                "required": ["targetId", "windowRef"]
            }
        },
        ]),
        json!([
        {
            "name": "command_run",
            "description": "Run an explicit executable with args on the guest (no implicit shell). Accepts caller-scoped requestId for idempotency, bounded waitMs (reaching waitMs does not cancel the process), and timeoutMs.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "targetId": { "type": "string" },
                    "requestId": { "type": "string" },
                    "executable": { "type": "string" },
                    "args": { "type": "array", "items": { "type": "string" } },
                    "cwd": { "type": "string" },
                    "env": { "type": "object", "additionalProperties": { "type": "string" } },
                    "elevation": { "type": "string", "enum": ["limited", "elevated"] },
                    "waitMs": { "type": "integer", "minimum": 0, "maximum": 12000 },
                    "timeoutMs": { "type": "integer", "minimum": 0, "maximum": 600000 }
                },
                "required": ["targetId", "executable", "elevation"]
            }
        },
        {
            "name": "command_read",
            "description": "Read incremental stdout/stderr from a retained guest command starting at cursor, reporting retention gaps and observed process exit.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "targetId": { "type": "string" },
                    "runId": { "type": "string" },
                    "cursor": { "type": "integer", "minimum": 0 }
                },
                "required": ["targetId", "runId", "cursor"]
            }
        },
        {
            "name": "command_stdin",
            "description": "Write stdin text and optional EOF to a retained guest command (idempotent by requestId; acceptance does not prove the process read it).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "targetId": { "type": "string" },
                    "requestId": { "type": "string" },
                    "runId": { "type": "string" },
                    "data": { "type": "string" },
                    "eof": { "type": "boolean" }
                },
                "required": ["targetId", "runId", "data"]
            }
        },
        {
            "name": "command_cancel",
            "description": "Request best-effort process-tree cancellation of a retained guest command and report cleanup as observed, pending, or unknown.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "targetId": { "type": "string" },
                    "runId": { "type": "string" }
                },
                "required": ["targetId", "runId"]
            }
        },
        {
            "name": "terminal_create",
            "description": "Create an interactive guest ConPTY terminal (idempotent by requestId).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "targetId": { "type": "string" },
                    "requestId": { "type": "string" },
                    "cols": { "type": "integer", "minimum": 1 },
                    "rows": { "type": "integer", "minimum": 1 },
                    "cwd": { "type": "string" }
                },
                "required": ["targetId", "cols", "rows"]
            }
        },
        {
            "name": "terminal_list",
            "description": "List guest interactive terminals without creating one.",
            "inputSchema": {
                "type": "object",
                "properties": { "targetId": { "type": "string" } },
                "required": ["targetId"]
            }
        },
        {
            "name": "terminal_control",
            "description": "Take a fresh writer grant on a terminal, which advances its epoch. Fails while a person holds the terminal.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "targetId": { "type": "string" },
                    "terminalId": { "type": "string" },
                    "holder": { "type": "string", "enum": ["agent"] }
                },
                "required": ["targetId", "terminalId", "holder"]
            }
        },
        {
            "name": "terminal_read",
            "description": "Read incremental output from an interactive guest ConPTY terminal starting at cursor.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "targetId": { "type": "string" },
                    "terminalId": { "type": "string" },
                    "cursor": { "type": "integer", "minimum": 0 }
                },
                "required": ["targetId", "terminalId", "cursor"]
            }
        },
        {
            "name": "terminal_input",
            "description": "Write input text to an interactive guest ConPTY terminal under the current writer epoch.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "targetId": { "type": "string" },
                    "terminalId": { "type": "string" },
                    "epoch": { "type": "integer", "minimum": 1 },
                    "data": { "type": "string" }
                },
                "required": ["targetId", "terminalId", "epoch", "data"]
            }
        },
        {
            "name": "terminal_resize",
            "description": "Resize an interactive guest ConPTY terminal under the current writer epoch.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "targetId": { "type": "string" },
                    "terminalId": { "type": "string" },
                    "epoch": { "type": "integer", "minimum": 1 },
                    "cols": { "type": "integer", "minimum": 1 },
                    "rows": { "type": "integer", "minimum": 1 }
                },
                "required": ["targetId", "terminalId", "epoch", "cols", "rows"]
            }
        },
        {
            "name": "terminal_close",
            "description": "Terminate an interactive guest ConPTY terminal under the current writer epoch.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "targetId": { "type": "string" },
                    "terminalId": { "type": "string" },
                    "epoch": { "type": "integer", "minimum": 1 }
                },
                "required": ["targetId", "terminalId", "epoch"]
            }
        },
        {
            "name": "file_read",
            "description": "Read a bounded slice of an absolute guest file path; returns whole-file SHA-256 at EOF.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "targetId": { "type": "string" },
                    "path": { "type": "string" },
                    "offset": { "type": "integer", "minimum": 0 },
                    "maxBytes": { "type": "integer", "minimum": 1, "maximum": 524288 },
                    "encoding": { "type": "string", "enum": ["utf8", "base64"] }
                },
                "required": ["targetId", "path", "maxBytes", "encoding"]
            }
        },
        {
            "name": "file_list",
            "description": "List entries in an absolute guest directory sorted by name with explicit truncation.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "targetId": { "type": "string" },
                    "path": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1 }
                },
                "required": ["targetId", "path", "limit"]
            }
        },
        {
            "name": "file_write",
            "description": "Write or stage resumable chunks to an absolute guest path with whole-file SHA-256 verification before atomic publish.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "targetId": { "type": "string" },
                    "path": { "type": "string" },
                    "offset": { "type": "integer", "minimum": 0 },
                    "dataBase64": { "type": "string" },
                    "totalSize": { "type": "integer", "minimum": 0 },
                    "expectedSha256": { "type": "string" },
                    "overwrite": { "type": "boolean" }
                },
                "required": ["targetId", "path", "offset", "dataBase64", "totalSize", "expectedSha256"]
            }
        },
        {
            "name": "clipboard_read",
            "description": "Read the guest clipboard text over RDP clipboard redirection. `cached` is true when the text was not freshly fetched from the guest. Fails with CLIPBOARD_DISABLED when the session was opened with clipboard: false.",
            "inputSchema": {
                "type": "object",
                "properties": { "targetId": { "type": "string" } },
                "required": ["targetId"]
            }
        },
        {
            "name": "clipboard_write",
            "description": "Place text (at most 512 KiB) on the guest clipboard over RDP clipboard redirection without pasting it. Fails with CLIPBOARD_DISABLED when the session was opened with clipboard: false.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "targetId": { "type": "string" },
                    "text": { "type": "string" }
                },
                "required": ["targetId", "text"]
            }
        },
        {
            "name": "project_list",
            "description": "List accessible Azure Dev Center projects and their devCenterUri endpoints via Azure Resource Graph.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        },
        {
            "name": "box_list",
            "description": "List the operator's Azure Dev Boxes and their live powerState / provisioningState.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "devCenterUri": { "type": "string", "description": "Optional https://*.devcenter.azure.com URI; omit to query all accessible Dev Centers." },
                    "projectName": { "type": "string", "description": "Optional Dev Center project name filter." }
                }
            }
        },
        {
            "name": "pool_list",
            "description": "List available Dev Box pools in a Dev Center project before provisioning.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "devCenterUri": { "type": "string" },
                    "projectName": { "type": "string" }
                },
                "required": ["devCenterUri", "projectName"]
            }
        },
        {
            "name": "box_create",
            "description": "Provision a new Azure Dev Box in the given project and pool (billable operation; requires explicit operator confirmation).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "devCenterUri": { "type": "string" },
                    "projectName": { "type": "string" },
                    "name": { "type": "string" },
                    "poolName": { "type": "string" }
                },
                "required": ["devCenterUri", "projectName", "name", "poolName"]
            }
        },
        {
            "name": "box_power",
            "description": "Start, stop, or hibernate an existing Azure Dev Box.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "devCenterUri": { "type": "string" },
                    "projectName": { "type": "string" },
                    "name": { "type": "string" },
                    "action": { "type": "string", "enum": ["start", "stop", "hibernate"] }
                },
                "required": ["devCenterUri", "projectName", "name", "action"]
            }
        }
        ]),
    ];
    for group in groups {
        if let Value::Array(items) = group {
            tools.extend(items);
        }
    }
    Value::Array(tools)
}
