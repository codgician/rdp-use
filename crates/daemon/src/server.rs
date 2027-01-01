use std::{collections::HashSet, io, net::IpAddr, path::PathBuf, sync::Arc, time::Duration};

use axum::{
    Extension, Json, Router,
    extract::{
        DefaultBodyLimit, Path, Query, Request, State,
        rejection::JsonRejection,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header, uri::Authority},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use rdp_use_protocol::{
    CanonicalTarget, ClipboardWriteRequest, DesktopInputRequest, DesktopObserveRequest,
    ipc::MAX_IPC_REQUEST_BYTES,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::{net::TcpListener, sync::broadcast, task, time};
use tower_http::services::{ServeDir, ServeFile};
use ts_rs::TS;
use uuid::Uuid;

use crate::{
    Caller, DaemonCore, DaemonError, OpenSessionRequest,
    avd::{self, AvdError, VaultStatus},
    devcenter::{DevCenterAuthStatus, DevCenterError, INVALID_IMPORT},
};

const STREAM_INTERVAL: Duration = Duration::from_millis(500);
static SEC_FETCH_SITE: HeaderName = HeaderName::from_static("sec-fetch-site");

#[derive(Default)]
pub struct ServerConfig {
    /// The person's token, generated at startup when absent.
    pub token: Option<String>,
    pub agent: Option<AgentAccess>,
    pub viewer_dir: Option<PathBuf>,
}

pub struct AgentAccess {
    pub token: String,
    /// Limits the agent to these targets; `None` gives it the operator's authority.
    pub targets: Option<HashSet<CanonicalTarget>>,
}

#[derive(Clone)]
struct Access {
    caller: Caller,
    targets: Option<Arc<HashSet<CanonicalTarget>>>,
}

impl Access {
    fn permits(&self, target: &CanonicalTarget) -> bool {
        self.targets
            .as_ref()
            .is_none_or(|targets| targets.contains(target))
    }

    fn check(&self, target: &CanonicalTarget) -> Result<(), DaemonError> {
        if !self.permits(target) {
            return Err(DaemonError::Forbidden);
        }
        Ok(())
    }

    /// Creating or powering a Dev Box reaches beyond any list of targets.
    fn check_unlimited(&self) -> Result<(), DaemonError> {
        if self.targets.is_some() {
            return Err(DaemonError::Forbidden);
        }
        Ok(())
    }
}

struct ServerState {
    core: Arc<DaemonCore>,
    base_url: String,
    token: String,
    token_hash: [u8; 32],
    agent: Option<AgentCredential>,
    login_lock: tokio::sync::Mutex<()>,
}

struct AgentCredential {
    token_hash: [u8; 32],
    targets: Option<Arc<HashSet<CanonicalTarget>>>,
}

type AppState = Arc<ServerState>;

/// Serve the API and optional viewer on an exact IPv4 or IPv6 loopback address.
pub async fn serve(
    listener: TcpListener,
    core: Arc<DaemonCore>,
    config: ServerConfig,
) -> io::Result<()> {
    let local_addr = listener.local_addr()?;
    if !is_loopback(local_addr.ip()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "listener must be bound to 127.0.0.1 or ::1",
        ));
    }
    let base_url = format!("http://{local_addr}");
    let token = config
        .token
        .unwrap_or_else(|| Uuid::new_v4().simple().to_string());
    validate_token(&token)?;
    let token_hash = hash_token(&token);
    let agent = config
        .agent
        .map(|agent| {
            validate_token(&agent.token)?;
            if agent.token == token {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "operator and agent tokens must differ",
                ));
            }
            Ok(AgentCredential {
                token_hash: hash_token(&agent.token),
                targets: agent.targets.map(Arc::new),
            })
        })
        .transpose()?;
    let state = Arc::new(ServerState {
        core,
        base_url,
        token,
        token_hash,
        agent,
        login_lock: tokio::sync::Mutex::new(()),
    });
    let api = Router::new()
        .route("/auth/status", get(auth_status))
        .route("/auth/import", post(auth_import))
        .route("/auth/login", post(auth_login))
        .route("/devbox/auth/status", get(devbox_auth_status))
        .route("/devbox/auth/import", post(devbox_auth_import))
        .route("/devbox/projects", get(devbox_projects))
        .route("/devbox/list", post(devbox_list))
        .route("/devbox/pools", post(devbox_pools))
        .route("/devbox/create", post(devbox_create))
        .route("/devbox/power", post(devbox_power))
        .route("/certificates/pending", get(pending_certificates))
        .route("/certificates/confirm", post(confirm_certificate))
        .route("/sessions", get(list_sessions))
        .route("/sessions/connect-progress", get(connect_progress))
        .route("/sessions/open", post(open_session))
        .route("/companion/bootstrap-stage", get(companion_bootstrap_stage))
        .route("/sessions/{target_id}", get(session))
        .route("/sessions/{target_id}/close", post(close_session))
        .route("/sessions/{target_id}/observe", post(observe))
        .route("/sessions/{target_id}/input", post(input))
        .route("/sessions/{target_id}/dvc", post(dvc_call))
        .route(
            "/sessions/{target_id}/clipboard",
            get(clipboard_read).post(clipboard_write),
        )
        .route("/sessions/{target_id}/takeover", post(takeover))
        .route("/sessions/{target_id}/trajectory", get(trajectory))
        .route("/sessions/{target_id}/stream", get(stream))
        .route("/recordings", get(list_recordings))
        .route("/recordings/{recording_id}/events", get(recording_events))
        .route(
            "/recordings/{recording_id}/frames/{frame}",
            get(recording_frame),
        )
        .fallback(api_not_found)
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            authorize,
        ))
        .route("/bootstrap", get(bootstrap));
    let mut router = Router::new().nest("/api/v1", api);
    if let Some(directory) = config.viewer_dir {
        let index = directory.join("index.html");
        router = router.fallback_service(ServeDir::new(directory).fallback(ServeFile::new(index)));
    } else {
        router = router.route("/", get(viewer_missing));
    }
    let router = router
        .layer(DefaultBodyLimit::max(MAX_IPC_REQUEST_BYTES))
        .layer(middleware::from_fn(loopback_host))
        .with_state(state);
    axum::serve(listener, router).await
}

pub(crate) fn is_loopback(address: IpAddr) -> bool {
    use std::net::{Ipv4Addr, Ipv6Addr};
    address == IpAddr::V4(Ipv4Addr::LOCALHOST) || address == IpAddr::V6(Ipv6Addr::LOCALHOST)
}

fn validate_token(token: &str) -> io::Result<()> {
    if token.is_empty() || token.len() > 512 || !token.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "bearer token must contain 1–512 visible ASCII bytes",
        ));
    }
    Ok(())
}

fn hash_token(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

fn equal_hash(left: &[u8; 32], right: &[u8; 32]) -> bool {
    left.iter()
        .zip(right)
        .fold(0, |diff, (left, right)| diff | (left ^ right))
        == 0
}

fn single_header<'a>(headers: &'a HeaderMap, name: &HeaderName) -> Result<Option<&'a str>, ()> {
    let headers = headers.get_all(name);
    let mut values = headers.iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(());
    }
    value.to_str().map(Some).map_err(|_| ())
}

fn local_authority(value: &str) -> Option<Authority> {
    if value.contains('@') {
        return None;
    }
    let authority = value.parse::<Authority>().ok()?;
    let host = authority.host();
    if !(host.eq_ignore_ascii_case("localhost") || matches!(host, "127.0.0.1" | "[::1]"))
        || authority.port().is_some_and(|port| port.as_u16() == 0)
        || (value.len() > host.len() && authority.port_u16().is_none())
    {
        return None;
    }
    Some(authority)
}

async fn loopback_host(mut request: Request, next: Next) -> Response {
    let Some(host) = single_header(request.headers(), &header::HOST)
        .ok()
        .flatten()
        .and_then(local_authority)
    else {
        return problem(
            StatusCode::FORBIDDEN,
            "INVALID_HOST",
            "a loopback Host header is required",
        );
    };
    request.extensions_mut().insert(host);
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

fn origin_matches(headers: &HeaderMap, host: &Authority) -> Result<bool, ()> {
    let Some(origin) = single_header(headers, &header::ORIGIN)? else {
        return Ok(false);
    };
    let origin_host = origin
        .strip_prefix("http://")
        .and_then(local_authority)
        .ok_or(())?;
    if origin_host.host().eq_ignore_ascii_case(host.host())
        && origin_host.port_u16().unwrap_or(80) == host.port_u16().unwrap_or(80)
    {
        Ok(true)
    } else {
        Err(())
    }
}

fn same_origin_fetch(headers: &HeaderMap) -> Result<bool, ()> {
    match single_header(headers, &SEC_FETCH_SITE)? {
        Some("same-origin") => Ok(true),
        None => Ok(false),
        Some(_) => Err(()),
    }
}

async fn viewer_missing() -> (
    StatusCode,
    [(header::HeaderName, &'static str); 1],
    &'static str,
) {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        "<!doctype html><html><body style=\"font-family:system-ui,sans-serif;padding:2rem;background:#0f172a;color:#e2e8f0\"><h2>rdp-use Viewer assets not found</h2><p>Build the Web Viewer SPA with <code>just build</code> (or <code>npm --prefix apps/viewer run build</code>) and restart the daemon, or pass <code>--viewer-dir &lt;path&gt;</code>.</p></body></html>",
    )
}

async fn api_not_found() -> Response {
    problem(StatusCode::NOT_FOUND, "NOT_FOUND", "API route not found")
}

async fn bootstrap(
    State(state): State<AppState>,
    Extension(host): Extension<Authority>,
    headers: HeaderMap,
) -> Response {
    match (origin_matches(&headers, &host), same_origin_fetch(&headers)) {
        (Ok(true), Ok(_)) | (Ok(false), Ok(true)) => {
            Json(json!({ "token": state.token })).into_response()
        }
        _ => problem(
            StatusCode::FORBIDDEN,
            "INVALID_ORIGIN",
            "same-origin bootstrap is required",
        ),
    }
}

#[derive(Deserialize)]
struct StreamToken {
    token: Option<String>,
}

async fn authorize(
    State(state): State<AppState>,
    Extension(host): Extension<Authority>,
    mut request: Request,
    next: Next,
) -> Response {
    let stream = request.method() == Method::GET && request.uri().path().ends_with("/stream");
    if stream && origin_matches(request.headers(), &host) != Ok(true) {
        return problem(
            StatusCode::FORBIDDEN,
            "INVALID_ORIGIN",
            "same-origin WebSocket origin is required",
        );
    }
    // No ambient credentials are accepted. Browsers must also pass the origin check
    // for POST; non-browser clients can use the Authorization header without Origin.
    if request.method() == Method::POST
        && (origin_matches(request.headers(), &host).is_err()
            || same_origin_fetch(request.headers()).is_err())
    {
        return problem(
            StatusCode::FORBIDDEN,
            "INVALID_ORIGIN",
            "cross-origin mutations are not allowed",
        );
    }
    let token = match single_header(request.headers(), &header::AUTHORIZATION) {
        Ok(Some(value)) => value.strip_prefix("Bearer ").map(hash_token),
        Ok(None) if stream => Query::<StreamToken>::try_from_uri(request.uri())
            .ok()
            .and_then(|query| query.0.token)
            .as_deref()
            .map(hash_token),
        _ => None,
    };
    let access = token.and_then(|hash| {
        if equal_hash(&hash, &state.token_hash) {
            return Some(Access {
                caller: Caller::LocalOperator,
                targets: None,
            });
        }
        let agent = state.agent.as_ref()?;
        equal_hash(&hash, &agent.token_hash).then(|| Access {
            caller: Caller::Agent,
            targets: agent.targets.clone(),
        })
    });
    let Some(access) = access else {
        return problem(
            StatusCode::UNAUTHORIZED,
            "UNAUTHORIZED",
            "a valid local bearer token is required",
        );
    };
    request.extensions_mut().insert(access);
    next.run(request).await
}

async fn blocking<T: Send + 'static>(
    core: Arc<DaemonCore>,
    operation: impl FnOnce(&DaemonCore) -> Result<T, DaemonError> + Send + 'static,
) -> Result<T, DaemonError> {
    // Dropping an HTTP future cannot cancel a dispatched worker operation or its outcome record.
    task::spawn_blocking(move || operation(&core))
        .await
        .map_err(|_| DaemonError::Internal)?
}

async fn auth_status(State(state): State<AppState>) -> Result<Json<VaultStatus>, DaemonError> {
    let status = blocking(Arc::clone(&state.core), |core| {
        avd::block_on(core.vault().status()).map_err(DaemonError::from)
    })
    .await?;
    Ok(Json(status))
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AuthLoginScope {
    #[default]
    All,
    Rdp,
    Devcenter,
}

#[derive(Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AuthLoginRequest {
    #[serde(default)]
    #[ts(as = "Option<_>", optional)]
    scope: AuthLoginScope,
    tenant_id: String,
    #[ts(optional)]
    login_hint: Option<String>,
}

#[derive(Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AuthLoginResponse {
    scope: AuthLoginScope,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    rdp: Option<VaultStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    dev_center: Option<DevCenterAuthStatus>,
}

fn validate_tenant_id(raw: &str) -> Result<String, DaemonError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || trimmed.starts_with('-')
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'))
    {
        return Err(DaemonError::InvalidRequest(
            "tenantId must be a valid Entra tenant ID or domain",
        ));
    }
    Ok(trimmed.to_owned())
}

fn validate_login_hint(raw: Option<String>) -> Result<Option<String>, DaemonError> {
    let Some(value) = raw else {
        return Ok(None);
    };
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > 256 || trimmed.starts_with('-') || trimmed.chars().any(char::is_control) {
        return Err(DaemonError::InvalidRequest(
            "loginHint contains invalid characters",
        ));
    }
    Ok(Some(trimmed.to_owned()))
}

fn desktop_login_binary() -> PathBuf {
    if let Some(path) = std::env::var_os("RDP_USE_DESKTOP_BIN").filter(|v| !v.is_empty()) {
        return PathBuf::from(path);
    }
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|dir| dir.join("rdp-use-desktop")))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("rdp-use-desktop"))
}

async fn auth_login(
    State(state): State<AppState>,
    Extension(access): Extension<Access>,
    Json(request): Json<AuthLoginRequest>,
) -> Response {
    if access.caller != Caller::LocalOperator {
        return DaemonError::Forbidden.into_response();
    }
    let tenant_id = match validate_tenant_id(&request.tenant_id) {
        Ok(v) => v,
        Err(err) => return err.into_response(),
    };
    let login_hint = match validate_login_hint(request.login_hint) {
        Ok(v) => v,
        Err(err) => return err.into_response(),
    };
    let Ok(_guard) = state.login_lock.try_lock() else {
        return problem(
            StatusCode::CONFLICT,
            "AUTH_LOGIN_IN_PROGRESS",
            "A sign-in window is already open on this host. Complete or close it first.",
        );
    };

    let scope_arg = match request.scope {
        AuthLoginScope::All => "all",
        AuthLoginScope::Rdp => "rdp",
        AuthLoginScope::Devcenter => "devcenter",
    };
    let desktop_bin = desktop_login_binary();
    let mut cmd = tokio::process::Command::new(&desktop_bin);
    cmd.arg("login")
        .arg("--scope")
        .arg(scope_arg)
        .arg("--tenant")
        .arg(&tenant_id)
        .env("RDP_USE_DAEMON_URL", &state.base_url)
        .env("RDP_USE_TOKEN", &state.token)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    if let Some(hint) = &login_hint {
        cmd.arg("--login-hint").arg(hint);
    }

    let child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            return problem(
                StatusCode::BAD_GATEWAY,
                "DESKTOP_HELPER_UNAVAILABLE",
                &format!(
                    "Could not launch embedded sign-in window '{}': {err}. Build rdp-use-desktop or use CLI sign-in.",
                    desktop_bin.display()
                ),
            );
        }
    };

    let output = match time::timeout(Duration::from_secs(300), child.wait_with_output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(err)) => {
            return problem(
                StatusCode::BAD_GATEWAY,
                "AUTH_LOGIN_FAILED",
                &format!("Embedded sign-in helper failed: {err}"),
            );
        }
        Err(_) => {
            return problem(
                StatusCode::GATEWAY_TIMEOUT,
                "AUTH_LOGIN_TIMEOUT",
                "Sign-in window timed out after 5 minutes.",
            );
        }
    };

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .map(str::trim)
            .unwrap_or("sign-in window closed before completion");
        return problem(StatusCode::CONFLICT, "AUTH_LOGIN_CANCELLED", detail);
    }

    let rdp = if request.scope != AuthLoginScope::Devcenter {
        match blocking(Arc::clone(&state.core), |core| {
            avd::block_on(core.vault().status()).map_err(DaemonError::from)
        })
        .await
        {
            Ok(status) => Some(status),
            Err(err) => return err.into_response(),
        }
    } else {
        None
    };
    let dev_center = if request.scope != AuthLoginScope::Rdp {
        match state.core.devcenter().status() {
            Ok(status) => Some(status),
            Err(err) => return devcenter_http_error(err),
        }
    } else {
        None
    };
    Json(AuthLoginResponse {
        scope: request.scope,
        rdp,
        dev_center,
    })
    .into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ImportAuthRequest {
    tenant_id: String,
    refresh_token: String,
}

async fn auth_import(
    State(state): State<AppState>,
    Extension(access): Extension<Access>,
    request: Result<Json<ImportAuthRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<Json<VaultStatus>, DaemonError> {
    if access.caller != Caller::LocalOperator {
        return Err(DaemonError::Forbidden);
    }
    // JSON extractor errors can quote invalid field values, including credentials.
    let Json(request) = request
        .map_err(|_| DaemonError::InvalidRequest("expected tenantId and refreshToken strings"))?;
    let status = blocking(Arc::clone(&state.core), move |core| {
        avd::block_on(
            core.vault()
                .import_refresh_token(request.tenant_id, request.refresh_token),
        )
        .map_err(DaemonError::from)
    })
    .await?;
    Ok(Json(status))
}

async fn devbox_auth_status(
    State(state): State<AppState>,
) -> Result<Json<DevCenterAuthStatus>, Response> {
    state
        .core
        .devcenter()
        .status()
        .map(Json)
        .map_err(devcenter_http_error)
}

async fn devbox_auth_import(
    State(state): State<AppState>,
    Extension(access): Extension<Access>,
    request: Result<Json<ImportAuthRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<Json<DevCenterAuthStatus>, Response> {
    if access.caller != Caller::LocalOperator {
        return Err(DaemonError::Forbidden.into_response());
    }
    let Json(request) = request.map_err(|_| {
        DaemonError::InvalidRequest("expected tenantId and refreshToken strings").into_response()
    })?;
    let status = task::spawn_blocking(move || {
        state
            .core
            .devcenter()
            .import_refresh_token(request.tenant_id, request.refresh_token)
    })
    .await
    .map_err(|_| DaemonError::Internal.into_response())?
    .map_err(|message| {
        if message == INVALID_IMPORT {
            DaemonError::InvalidRequest(INVALID_IMPORT).into_response()
        } else {
            problem(
                StatusCode::INTERNAL_SERVER_ERROR,
                "DEVCENTER_VAULT_ERROR",
                &message,
            )
        }
    })?;
    Ok(Json(status))
}

#[derive(Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct DevBoxListRequest {
    #[ts(optional)]
    dev_center_uri: Option<String>,
    #[ts(optional)]
    project_name: Option<String>,
    #[serde(default)]
    #[ts(optional)]
    refresh: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DevBoxPoolListRequest {
    dev_center_uri: String,
    project_name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DevBoxCreateRequest {
    dev_center_uri: String,
    project_name: String,
    name: String,
    pool_name: String,
}

#[derive(Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct DevBoxPowerRequest {
    dev_center_uri: String,
    project_name: String,
    name: String,
    action: crate::devcenter::PowerAction,
}

fn devcenter_http_error(error: DevCenterError) -> Response {
    let (status, code) = match &error {
        DevCenterError::AuthRequired | DevCenterError::RefreshRejected(_) => {
            (StatusCode::CONFLICT, "DEVCENTER_AUTH_REQUIRED")
        }
        DevCenterError::Vault(_) => (StatusCode::INTERNAL_SERVER_ERROR, "DEVCENTER_VAULT_ERROR"),
        _ => (StatusCode::BAD_GATEWAY, "DEVCENTER_ERROR"),
    };
    problem(status, code, &error.to_string())
}

async fn devbox_projects(
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, Response> {
    let projects = state
        .core
        .devcenter()
        .project_list(false)
        .await
        .map_err(devcenter_http_error)?;
    Ok(Json(json!({ "projects": projects })))
}

async fn devbox_list(
    State(state): State<AppState>,
    Json(req): Json<DevBoxListRequest>,
) -> Result<Json<serde_json::Value>, Response> {
    let boxes = state
        .core
        .devcenter()
        .box_list(
            req.dev_center_uri.as_deref(),
            req.project_name.as_deref(),
            req.refresh.unwrap_or_default(),
        )
        .await
        .map_err(devcenter_http_error)?;
    Ok(Json(json!({ "boxes": boxes })))
}

async fn devbox_pools(
    State(state): State<AppState>,
    Json(req): Json<DevBoxPoolListRequest>,
) -> Result<Json<serde_json::Value>, Response> {
    let pools = state
        .core
        .devcenter()
        .pool_list(&req.dev_center_uri, &req.project_name)
        .await
        .map_err(devcenter_http_error)?;
    Ok(Json(json!({ "pools": pools })))
}

async fn devbox_create(
    State(state): State<AppState>,
    Extension(access): Extension<Access>,
    Json(req): Json<DevBoxCreateRequest>,
) -> Result<Json<crate::devcenter::DevBoxOperationResult>, Response> {
    access
        .check_unlimited()
        .map_err(IntoResponse::into_response)?;
    state
        .core
        .devcenter()
        .box_create(
            &req.dev_center_uri,
            &req.project_name,
            &req.name,
            &req.pool_name,
        )
        .await
        .map(Json)
        .map_err(devcenter_http_error)
}

async fn devbox_power(
    State(state): State<AppState>,
    Extension(access): Extension<Access>,
    Json(req): Json<DevBoxPowerRequest>,
) -> Result<Json<crate::devcenter::DevBoxOperationResult>, Response> {
    access
        .check_unlimited()
        .map_err(IntoResponse::into_response)?;
    state
        .core
        .devcenter()
        .box_power(
            &req.dev_center_uri,
            &req.project_name,
            &req.name,
            req.action,
        )
        .await
        .map(Json)
        .map_err(devcenter_http_error)
}

fn target(value: &str, access: &Access) -> Result<CanonicalTarget, DaemonError> {
    let target = value
        .parse()
        .map_err(|_| DaemonError::InvalidRequest("invalid canonical target ID"))?;
    access.check(&target)?;
    Ok(target)
}

#[derive(Serialize)]
struct SessionsBody {
    sessions: Vec<rdp_use_protocol::SessionSummary>,
}

#[derive(Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ConnectProgressResponse {
    pub in_progress: Vec<crate::session::ConnectProgress>,
}

async fn list_sessions(
    State(state): State<AppState>,
    Extension(access): Extension<Access>,
) -> Result<impl IntoResponse, DaemonError> {
    let mut sessions = blocking(Arc::clone(&state.core), DaemonCore::sessions).await?;
    sessions.retain(|session| access.permits(&session.target_id));
    Ok(Json(SessionsBody { sessions }))
}

async fn connect_progress(
    State(state): State<AppState>,
    Extension(access): Extension<Access>,
) -> Json<ConnectProgressResponse> {
    let mut in_progress = state.core.connect_progress();
    in_progress.retain(|entry| {
        entry
            .target_id
            .parse::<CanonicalTarget>()
            .is_ok_and(|target| access.permits(&target))
    });
    Json(ConnectProgressResponse { in_progress })
}

async fn pending_certificates(
    State(state): State<AppState>,
    Extension(access): Extension<Access>,
) -> Result<impl IntoResponse, DaemonError> {
    if access.caller != Caller::LocalOperator {
        return Err(DaemonError::Forbidden);
    }
    let certificates = blocking(Arc::clone(&state.core), DaemonCore::pending_certificates).await?;
    Ok(Json(json!({ "certificates": certificates })))
}

#[derive(Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ConfirmCertificateRequest {
    target_id: CanonicalTarget,
    /// The fingerprint the person was shown.
    sha256: String,
}

async fn confirm_certificate(
    State(state): State<AppState>,
    Extension(access): Extension<Access>,
    Json(request): Json<ConfirmCertificateRequest>,
) -> Result<impl IntoResponse, DaemonError> {
    if access.caller != Caller::LocalOperator {
        return Err(DaemonError::Forbidden);
    }
    blocking(Arc::clone(&state.core), move |core| {
        core.confirm_certificate(&request.target_id, &request.sha256)
    })
    .await?;
    Ok(Json(json!({ "confirmed": true })))
}

/// Says what is wrong with a request and where, without the value: it may be a password.
fn without_values(rejection: &JsonRejection) -> String {
    let text = rejection.body_text();
    let Some(value) = ["invalid type: ", "invalid value: "]
        .iter()
        .filter_map(|kind| text.find(kind))
        .min()
    else {
        return text;
    };
    // The value can contain anything, but what was expected always comes last.
    let expected = text[value..]
        .rsplit_once(", expected ")
        .map_or("another value", |(_, expected)| expected);
    format!("{}expected {expected}", &text[..value])
}

async fn open_session(
    State(state): State<AppState>,
    Extension(access): Extension<Access>,
    request: Result<Json<OpenSessionRequest>, JsonRejection>,
) -> Result<impl IntoResponse, DaemonError> {
    let Json(request) =
        request.map_err(|rejection| DaemonError::MalformedRequest(without_values(&rejection)))?;
    access.check(&request.target_id)?;
    let session = blocking(Arc::clone(&state.core), move |core| {
        core.open_session_as(request, access.caller)
    })
    .await?;
    Ok(Json(session))
}

async fn close_session(
    State(state): State<AppState>,
    Extension(access): Extension<Access>,
    Path(value): Path<String>,
) -> Result<impl IntoResponse, DaemonError> {
    let target = target(&value, &access)?;
    blocking(Arc::clone(&state.core), move |core| {
        core.close_session(&target, access.caller)
    })
    .await?;
    Ok(Json(json!({ "closed": true })))
}

#[derive(Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ObserveRequest {
    #[ts(optional, type = "number")]
    generation: Option<u64>,
    #[ts(optional)]
    region: Option<rdp_use_protocol::Rect>,
    #[ts(optional)]
    since: Option<String>,
    #[ts(optional, type = "number")]
    settle_ms: Option<u64>,
}

async fn observe(
    State(state): State<AppState>,
    Extension(access): Extension<Access>,
    Path(value): Path<String>,
    Json(request): Json<ObserveRequest>,
) -> Result<impl IntoResponse, DaemonError> {
    let target = target(&value, &access)?;
    let observe = DesktopObserveRequest {
        region: request.region,
        since: request.since,
        settle_ms: request.settle_ms,
    };
    let observation = blocking(Arc::clone(&state.core), move |core| {
        core.observe_current(&target, request.generation, access.caller, observe)
    })
    .await?;
    Ok(Json(observation))
}

async fn input(
    State(state): State<AppState>,
    Extension(access): Extension<Access>,
    Path(value): Path<String>,
    Json(request): Json<DesktopInputRequest>,
) -> Result<impl IntoResponse, DaemonError> {
    let target = target(&value, &access)?;
    let result = blocking(Arc::clone(&state.core), move |core| {
        core.send_input(&target, access.caller, request)
    })
    .await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DvcCallBody {
    #[serde(default)]
    request_id: Option<String>,
    op: rdp_use_protocol::dvc::DvcOp,
}

async fn session(
    State(state): State<AppState>,
    Extension(access): Extension<Access>,
    Path(value): Path<String>,
) -> Result<impl IntoResponse, DaemonError> {
    let target = target(&value, &access)?;
    let summary = blocking(Arc::clone(&state.core), move |core| core.session(&target)).await?;
    Ok(Json(summary))
}

async fn dvc_call(
    State(state): State<AppState>,
    Extension(access): Extension<Access>,
    Path(value): Path<String>,
    Json(request): Json<DvcCallBody>,
) -> Result<impl IntoResponse, DaemonError> {
    let target = target(&value, &access)?;
    let response = blocking(Arc::clone(&state.core), move |core| {
        core.dvc_call(&target, access.caller, request.op, request.request_id)
    })
    .await?;
    Ok(Json(response))
}

async fn clipboard_read(
    State(state): State<AppState>,
    Extension(access): Extension<Access>,
    Path(value): Path<String>,
) -> Result<impl IntoResponse, DaemonError> {
    let target = target(&value, &access)?;
    let response = blocking(Arc::clone(&state.core), move |core| {
        core.clipboard_read(&target, access.caller)
    })
    .await?;
    Ok(Json(response))
}

async fn clipboard_write(
    State(state): State<AppState>,
    Extension(access): Extension<Access>,
    Path(value): Path<String>,
    Json(request): Json<ClipboardWriteRequest>,
) -> Result<impl IntoResponse, DaemonError> {
    let target = target(&value, &access)?;
    let response = blocking(Arc::clone(&state.core), move |core| {
        core.clipboard_write(&target, access.caller, request.text)
    })
    .await?;
    Ok(Json(response))
}

async fn companion_bootstrap_stage(State(state): State<AppState>) -> Response {
    let Some(dir) = state.core.bootstrap_drive_dir() else {
        return problem(
            StatusCode::NOT_FOUND,
            "BOOTSTRAP_DRIVE_UNAVAILABLE",
            "companion release drive is not configured (build with `nix build` or set RDP_USE_BOOTSTRAP_DRIVE_DIR)",
        );
    };
    let manifest_path = dir.join("release-manifest.json");
    let manifest: serde_json::Value = match std::fs::read_to_string(&manifest_path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
    {
        Some(v) => v,
        None => {
            return problem(
                StatusCode::INTERNAL_SERVER_ERROR,
                "BOOTSTRAP_MANIFEST_MISSING",
                &format!(
                    "release-manifest.json missing or invalid in {}",
                    dir.display()
                ),
            );
        }
    };
    let sha256 = manifest
        .get("sha256")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let bytes = manifest
        .get("bytes")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let version = manifest
        .get("version")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let install_command = format!(
        "powershell.exe -NoProfile -ExecutionPolicy Bypass -File \\\\tsclient\\RdpUseRelease\\install-companion.ps1 -Sha256 {sha256}"
    );
    Json(json!({
        "staged": true,
        "driveName": "RdpUseRelease",
        "guestDrivePath": "\\\\tsclient\\RdpUseRelease",
        "version": version,
        "sha256": sha256,
        "bytes": bytes,
        "installCommand": install_command,
    }))
    .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TakeoverRequest {
    active: bool,
}

async fn takeover(
    State(state): State<AppState>,
    Extension(access): Extension<Access>,
    Path(value): Path<String>,
    Json(request): Json<TakeoverRequest>,
) -> Result<impl IntoResponse, DaemonError> {
    let target = target(&value, &access)?;
    let session = blocking(Arc::clone(&state.core), move |core| {
        core.set_takeover(&target, access.caller, request.active)
    })
    .await?;
    Ok(Json(session))
}

#[derive(Serialize)]
struct EventsBody {
    events: Vec<rdp_use_protocol::TrajectoryEvent>,
}

async fn trajectory(
    State(state): State<AppState>,
    Extension(access): Extension<Access>,
    Path(value): Path<String>,
) -> Result<impl IntoResponse, DaemonError> {
    let target = target(&value, &access)?;
    let events = blocking(Arc::clone(&state.core), move |core| core.events(&target)).await?;
    Ok(Json(EventsBody { events }))
}

async fn list_recordings(
    State(state): State<AppState>,
    Extension(access): Extension<Access>,
) -> Result<impl IntoResponse, DaemonError> {
    let mut recordings = blocking(Arc::clone(&state.core), DaemonCore::recordings).await?;
    recordings.retain(|recording| access.permits(&recording.target_id));
    Ok(Json(json!({ "recordings": recordings })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RecordingEventsQuery {
    #[serde(default)]
    after_seq: u64,
    limit: Option<usize>,
}

/// Events after `afterSeq`, oldest first; `more` says whether `limit` cut the list short.
async fn recording_events(
    State(state): State<AppState>,
    Extension(access): Extension<Access>,
    Path(id): Path<String>,
    Query(query): Query<RecordingEventsQuery>,
) -> Result<impl IntoResponse, DaemonError> {
    let (events, more) = blocking(Arc::clone(&state.core), move |core| {
        access.check(&core.recording(&id)?.target_id)?;
        let mut events = core.recording_events(&id)?;
        events.retain(|event| event.metadata.seq > query.after_seq);
        let limit = query.limit.unwrap_or(usize::MAX);
        let more = events.len() > limit;
        events.truncate(limit);
        Ok((events, more))
    })
    .await?;
    Ok(Json(json!({ "events": events, "more": more })))
}

async fn recording_frame(
    State(state): State<AppState>,
    Extension(access): Extension<Access>,
    Path((id, frame)): Path<(String, String)>,
) -> Result<impl IntoResponse, DaemonError> {
    let png = blocking(Arc::clone(&state.core), move |core| {
        access.check(&core.recording(&id)?.target_id)?;
        core.recording_frame(&id, &frame)
    })
    .await?;
    Ok(([(header::CONTENT_TYPE, "image/png")], png))
}

async fn stream(
    State(state): State<AppState>,
    Extension(access): Extension<Access>,
    Path(value): Path<String>,
    upgrade: WebSocketUpgrade,
) -> Result<Response, DaemonError> {
    let target = target(&value, &access)?;
    let events = blocking(Arc::clone(&state.core), {
        let target = target.clone();
        move |core| core.subscribe(&target)
    })
    .await?;
    let core = Arc::clone(&state.core);
    Ok(upgrade
        .max_message_size(1024)
        .max_frame_size(1024)
        .on_upgrade(move |socket| async move {
            stream_session(socket, core, target, access.caller, events).await;
        }))
}

#[derive(Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StreamFrame<'a> {
    #[serde(rename = "type")]
    #[ts(type = "\"frame\"")]
    kind: &'static str,
    observation_id: &'a str,
    #[ts(type = "number")]
    generation: u64,
    width: u32,
    height: u32,
    png_base64: String,
}

#[derive(Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionConflict {
    #[ts(type = "\"SESSION_CONFLICT\"")]
    code: &'static str,
    message: String,
    active_user: String,
    active_target_id: CanonicalTarget,
    #[ts(type = "number")]
    generation: u64,
}

async fn stream_session(
    mut socket: WebSocket,
    core: Arc<DaemonCore>,
    target: CanonicalTarget,
    caller: Caller,
    mut events: broadcast::Receiver<Arc<rdp_use_protocol::TrajectoryEvent>>,
) {
    let mut ticks = time::interval(STREAM_INTERVAL);
    ticks.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    let mut since = None;
    loop {
        let message = tokio::select! {
            received = socket.recv() => {
                if matches!(received, None | Some(Err(_) | Ok(Message::Close(_)))) {
                    break;
                }
                continue;
            }
            event = events.recv() => {
                match event {
                    Ok(event) => serde_json::to_string(event.as_ref()),
                    Err(_) => break,
                }
            }
            _ = ticks.tick() => {
                let target = target.clone();
                let previous = since.take();
                let Ok(frame) = blocking(Arc::clone(&core), move |core| core.stream_frame(&target, caller, previous)).await else {
                    continue;
                };
                let message = frame.png_base64.map(|png_base64| serde_json::to_string(&StreamFrame {
                    kind: "frame", observation_id: &frame.observation_id, generation: frame.generation,
                    width: frame.width, height: frame.height, png_base64,
                }));
                since = Some(frame.observation_id);
                let Some(message) = message else { continue };
                message
            }
        };
        let Ok(message) = message else { break };
        if socket.send(Message::Text(message.into())).await.is_err() {
            break;
        }
    }
}

fn problem(status: StatusCode, code: &str, message: &str) -> Response {
    (status, Json(json!({ "code": code, "message": message }))).into_response()
}

impl IntoResponse for DaemonError {
    fn into_response(self) -> Response {
        use DaemonError::*;
        let (status, code) = match &self {
            SessionConflict {
                active_user,
                active_target_id,
                generation,
            } => {
                return (
                    StatusCode::CONFLICT,
                    Json(self::SessionConflict {
                        code: "SESSION_CONFLICT",
                        message: self.to_string(),
                        active_user: active_user.clone(),
                        active_target_id: active_target_id.clone(),
                        generation: *generation,
                    }),
                )
                    .into_response();
            }
            CertificateUnconfirmed {
                certificate,
                caller: Caller::LocalOperator,
            } => {
                return (
                    StatusCode::CONFLICT,
                    Json(json!({
                        "code": "CERTIFICATE_UNCONFIRMED",
                        "message": self.to_string(),
                        "certificate": certificate,
                    })),
                )
                    .into_response();
            }
            CertificateUnconfirmed { .. } => (StatusCode::CONFLICT, "CERTIFICATE_UNCONFIRMED"),
            CertificateMismatch => (StatusCode::CONFLICT, "CERTIFICATE_MISMATCH"),
            DirectCredentialsRequired => (StatusCode::CONFLICT, "DIRECT_RDP_AUTH_REQUIRED"),
            SecretRequired { .. } => (StatusCode::CONFLICT, "SECRET_REQUIRED"),
            DirectCredentialsFile => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "DIRECT_RDP_CREDENTIALS_FILE",
            ),
            Certificates(_) => (StatusCode::INTERNAL_SERVER_ERROR, "CERTIFICATE_STORE_ERROR"),
            PreferenceConflict => (StatusCode::CONFLICT, "PREFERENCE_CONFLICT"),
            SessionNotFound => (StatusCode::NOT_FOUND, "SESSION_NOT_FOUND"),
            RecordingNotFound => (StatusCode::NOT_FOUND, "RECORDING_NOT_FOUND"),
            StaleGeneration { .. } => (StatusCode::CONFLICT, "STALE_GENERATION"),
            StaleObservation => (StatusCode::CONFLICT, "STALE_OBSERVATION"),
            SessionInterrupted { .. } => (StatusCode::CONFLICT, "SESSION_INTERRUPTED"),
            SessionReconnecting { .. } => (StatusCode::SERVICE_UNAVAILABLE, "SESSION_RECONNECTING"),
            Forbidden => (StatusCode::FORBIDDEN, "FORBIDDEN"),
            HumanTakeover => (StatusCode::CONFLICT, "HUMAN_TAKEOVER"),
            ClipboardDisabled => (StatusCode::CONFLICT, "CLIPBOARD_DISABLED"),
            ClipboardFailed(_) => (StatusCode::BAD_GATEWAY, "CLIPBOARD_FAILED"),
            InvalidRequest(_) | MalformedRequest(_) | Frame(_) => {
                (StatusCode::BAD_REQUEST, "INVALID_REQUEST")
            }
            WorkerUnavailable(_) => (StatusCode::BAD_GATEWAY, "WORKER_UNAVAILABLE"),
            Avd(AvdError::InvalidImport) => (StatusCode::BAD_REQUEST, "INVALID_REQUEST"),
            Avd(AvdError::MissingRefreshToken | AvdError::RefreshRejected(_)) => {
                (StatusCode::CONFLICT, "AVD_AUTH_REQUIRED")
            }
            Avd(AvdError::AccountChanged) => (StatusCode::CONFLICT, "AVD_ACCOUNT_CHANGED"),
            Avd(AvdError::ReadVault | AvdError::VaultPermissions | AvdError::WriteVault) => {
                (StatusCode::INTERNAL_SERVER_ERROR, "AVD_VAULT_ERROR")
            }
            Avd(AvdError::BoxNotFound) => (StatusCode::NOT_FOUND, "AVD_BOX_NOT_FOUND"),
            Avd(_) => (StatusCode::BAD_GATEWAY, "AVD_UNAVAILABLE"),
            Trajectory(_) | Internal => (StatusCode::INTERNAL_SERVER_ERROR, "DAEMON_ERROR"),
        };
        problem(status, code, &self.to_string())
    }
}
