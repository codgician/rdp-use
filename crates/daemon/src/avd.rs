use std::{
    borrow::Cow,
    fs::{self, File, OpenOptions},
    future::Future,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use percent_encoding::percent_decode_str;
use rdp_use_protocol::ipc::AvdConnectAuth;
use reqwest::{Client, StatusCode, Url, redirect::Policy};
use roxmltree::Document;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use tokio::{runtime, sync::Mutex};
use uuid::Uuid;

use crate::auth_pipe::{OAuthError, unix_time_ms, valid_tenant};

pub const MSRDC_CLIENT_ID: &str = "a85cf173-4192-42f8-81fa-777a763e6e2c";
const GATEWAY_SCOPE: &str = "https://www.wvd.microsoft.com/.default offline_access";
const GATEWAY_TOKEN_SKEW: Duration = Duration::from_secs(60);
const DEFAULT_GATEWAY_TOKEN_LIFETIME: Duration = Duration::from_secs(3000);
const DISCOVERY: &str = "https://rdweb.wvd.microsoft.com/api/arm/feeddiscovery";
const USER_AGENT: &str = "com.microsoft.rdc.windows.msrdc.x64/1.2.5326.0";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(45);
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Error)]
pub enum AvdError {
    #[error("tenantId must be an Entra tenant ID or domain, and refreshToken must not be empty")]
    InvalidImport,
    #[error("no RDP refresh token is imported")]
    MissingRefreshToken,
    #[error("could not read the RDP token vault")]
    ReadVault,
    #[error("the RDP token vault must be a private regular file")]
    VaultPermissions,
    #[error("could not save the RDP token vault")]
    WriteVault,
    #[error("could not initialize AVD networking")]
    Client,
    #[error("the worker requested an invalid AVD PoP token scope")]
    InvalidPopScope,
    #[error("Entra token request failed")]
    TokenRequest,
    #[error("{0}")]
    RefreshRejected(String),
    #[error("RDP account changed during request; retry")]
    AccountChanged,
    #[error("Entra did not issue an RDP access token (HTTP {0})")]
    TokenStatus(StatusCode),
    #[error("Entra returned an invalid RDP access token response")]
    TokenResponse,
    #[error("AVD {stage} request failed: {detail}")]
    FeedRequest { stage: &'static str, detail: String },
    #[error("AVD {stage} request failed (HTTP {status})")]
    FeedStatus {
        stage: &'static str,
        status: StatusCode,
    },
    #[error("AVD feed discovery did not complete before the deadline")]
    FeedTimeout,
    #[error("AVD returned invalid feed discovery data")]
    InvalidDiscovery,
    #[error("AVD returned invalid workspace feed data")]
    InvalidWorkspace,
    #[error("the Dev Box was not found in the AVD workspace feeds")]
    BoxNotFound,
    #[error("the AVD launch file is missing required connection settings or has invalid encoding")]
    InvalidLaunchFile,
}

#[derive(Debug, Default, Serialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
pub struct VaultStatus {
    pub has_refresh_token: bool,
    pub tenant_id: Option<String>,
    pub amr: Vec<String>,
    pub phishing_resistant: bool,
    /// Unix time in milliseconds when the credentials were imported.
    #[ts(type = "number | null")]
    pub issued_at: Option<u64>,
    /// Unix time in milliseconds of the last successful token redemption.
    #[ts(type = "number | null")]
    pub last_refreshed_at: Option<u64>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct VaultEntry {
    tenant_id: String,
    refresh_token: String,
    amr: Vec<String>,
    phishing_resistant: bool,
    #[serde(default)]
    issued_at: Option<u64>,
    last_refreshed_at: Option<u64>,
}

impl VaultEntry {
    fn status(&self) -> VaultStatus {
        VaultStatus {
            has_refresh_token: true,
            tenant_id: Some(self.tenant_id.clone()),
            amr: self.amr.clone(),
            phishing_resistant: self.phishing_resistant,
            issued_at: self.issued_at,
            last_refreshed_at: self.last_refreshed_at,
        }
    }
}

#[derive(Default)]
struct VaultState {
    entry: Option<VaultEntry>,
    loaded: bool,
    gateway_cache: Option<(String, Instant)>,
    generation: u64,
}

impl VaultState {
    fn load(&mut self, path: Option<&Path>) -> Result<(), AvdError> {
        if !self.loaded {
            self.entry = path.map_or(Ok(None), load_vault)?;
            self.loaded = true;
        }
        Ok(())
    }

    fn cached_gateway(&self) -> Option<String> {
        let (token, expires_at) = self.gateway_cache.as_ref()?;
        (expires_at.saturating_duration_since(Instant::now()) > GATEWAY_TOKEN_SKEW)
            .then(|| token.clone())
    }

    fn check_generation(&self, expected: u64) -> Result<(), AvdError> {
        if self.generation == expected {
            Ok(())
        } else {
            Err(AvdError::AccountChanged)
        }
    }
}

struct VaultInner {
    path: Option<PathBuf>,
    state: Mutex<VaultState>,
    // Gateway and PoP requests must redeem the latest rotating refresh token in order.
    redemption: Mutex<()>,
}

pub struct RdpTokenVault {
    inner: Arc<VaultInner>,
}

impl RdpTokenVault {
    pub fn new(path: Option<PathBuf>) -> Self {
        Self {
            inner: Arc::new(VaultInner {
                path,
                state: Mutex::default(),
                redemption: Mutex::default(),
            }),
        }
    }

    pub async fn import_refresh_token(
        &self,
        tenant_id: String,
        refresh_token: String,
    ) -> Result<VaultStatus, AvdError> {
        if !valid_tenant(&tenant_id) || refresh_token.trim().is_empty() {
            return Err(AvdError::InvalidImport);
        }
        let mut state = self.inner.state.lock().await;
        let entry = VaultEntry {
            tenant_id,
            refresh_token,
            amr: Vec::new(),
            phishing_resistant: false,
            issued_at: unix_time_ms(),
            last_refreshed_at: None,
        };
        self.inner.persist(&entry)?;
        let status = entry.status();
        state.entry = Some(entry);
        state.loaded = true;
        state.gateway_cache = None;
        state.generation += 1;
        Ok(status)
    }

    pub async fn status(&self) -> Result<VaultStatus, AvdError> {
        let mut state = self.inner.state.lock().await;
        state.load(self.inner.path.as_deref())?;
        Ok(state
            .entry
            .as_ref()
            .map_or_else(VaultStatus::default, VaultEntry::status))
    }

    pub async fn redeem_gateway_bearer(&self) -> Result<String, AvdError> {
        self.redeem(GATEWAY_SCOPE.into(), None).await
    }

    pub async fn redeem_aad_pop_token(
        &self,
        scope: &str,
        req_cnf: &str,
    ) -> Result<String, AvdError> {
        // FreeRDP URL-encodes this scope itself. Decode before reqwest form-encodes it.
        let scope = percent_decode_str(scope)
            .decode_utf8()
            .map_err(|_| AvdError::InvalidPopScope)?;
        if !valid_pop_scope(&scope) || req_cnf.is_empty() {
            return Err(AvdError::InvalidPopScope);
        }
        let normalized_cnf = normalize_req_cnf(req_cnf).unwrap_or_else(|| req_cnf.to_owned());
        let full_scope = format!("{scope} offline_access");
        self.redeem(full_scope.into(), Some(normalized_cnf)).await
    }

    async fn redeem(
        &self,
        scope: Cow<'static, str>,
        req_cnf: Option<String>,
    ) -> Result<String, AvdError> {
        let generation = {
            let state = self.inner.state.lock().await;
            if req_cnf.is_none()
                && let Some(token) = state.cached_gateway()
            {
                return Ok(token);
            }
            state.generation
        };
        // Dropping a Connect request must not interrupt refresh token rotation.
        let inner = Arc::clone(&self.inner);
        tokio::spawn(async move { inner.redeem(&scope, req_cnf.as_deref(), generation).await })
            .await
            .map_err(|_| AvdError::TokenRequest)?
    }
}

impl VaultInner {
    fn persist(&self, entry: &VaultEntry) -> Result<(), AvdError> {
        if let Some(path) = &self.path {
            write_vault(path, entry).map_err(|_| AvdError::WriteVault)?;
        }
        Ok(())
    }

    async fn redeem(
        self: Arc<Self>,
        scope: &str,
        req_cnf: Option<&str>,
        generation: u64,
    ) -> Result<String, AvdError> {
        let _redemption = self.redemption.lock().await;
        let gateway = req_cnf.is_none();
        let request = {
            let mut state = self.state.lock().await;
            state.check_generation(generation)?;
            if gateway && let Some(token) = state.cached_gateway() {
                return Ok(token);
            }
            state.load(self.path.as_deref())?;
            let entry = state.entry.as_ref().ok_or(AvdError::MissingRefreshToken)?;
            let endpoint = format!(
                "https://login.microsoftonline.com/{}/oauth2/v2.0/token",
                entry.tenant_id
            );
            let form = [
                ("grant_type", "refresh_token"),
                ("client_id", MSRDC_CLIENT_ID),
                ("refresh_token", entry.refresh_token.as_str()),
                ("scope", scope),
                ("token_type", "pop"),
                ("req_cnf", req_cnf.unwrap_or_default()),
            ];
            http_client()?
                .post(endpoint)
                .form(if gateway { &form[..4] } else { &form[..] })
        };
        let started_at = Instant::now();
        let response = request.send().await.map_err(|_| AvdError::TokenRequest)?;
        if !response.status().is_success() {
            let status = response.status();
            let rejection = response
                .json::<OAuthError>()
                .await
                .ok()
                .and_then(|error| error.refresh_rejection("RDP"));
            self.state.lock().await.check_generation(generation)?;
            return Err(rejection.map_or(AvdError::TokenStatus(status), AvdError::RefreshRejected));
        }
        let token = response
            .json::<TokenResponse>()
            .await
            .map_err(|_| AvdError::TokenResponse)?;
        if token.access_token.is_empty() {
            return Err(AvdError::TokenResponse);
        }
        let inner = Arc::clone(&self);
        tokio::task::spawn_blocking(move || {
            let mut state = inner.state.blocking_lock();
            state.check_generation(generation)?;
            let entry = state
                .entry
                .as_mut()
                .expect("redemption started with a vault entry");
            if let Some(refresh_token) = token.refresh_token.filter(|value| !value.is_empty()) {
                entry.refresh_token = refresh_token;
            }
            if !gateway {
                entry.amr = auth_methods(&token.access_token);
                entry.phishing_resistant = entry.amr.iter().any(|method| method == "fido");
            }
            entry.last_refreshed_at = unix_time_ms();
            // Keep the rotated token in memory even if saving it fails.
            inner.persist(entry)?;
            if gateway {
                let lifetime = token
                    .expires_in
                    .map_or(DEFAULT_GATEWAY_TOKEN_LIFETIME, Duration::from_secs);
                state.gateway_cache = started_at
                    .checked_add(lifetime)
                    .filter(|expiry| {
                        expiry.saturating_duration_since(Instant::now()) > GATEWAY_TOKEN_SKEW
                    })
                    .map(|expiry| (token.access_token.clone(), expiry));
            }
            Ok(token.access_token)
        })
        .await
        .map_err(|_| AvdError::WriteVault)?
    }
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: Option<u64>,
}

fn valid_pop_scope(scope: &str) -> bool {
    let scope = scope.strip_suffix(" offline_access").unwrap_or(scope);
    let Some((resource, "user_impersonation")) = scope.rsplit_once('/') else {
        return false;
    };
    let Some((scheme, rest)) = resource.split_once("://") else {
        return false;
    };
    let Some((host, path)) = rest.split_once('/') else {
        return false;
    };
    let Some((kind, target)) = path.split_once('/') else {
        return false;
    };
    scheme.eq_ignore_ascii_case("ms-device-service")
        && host.eq_ignore_ascii_case("termsrv.wvd.microsoft.com")
        && (kind.eq_ignore_ascii_case("name") || kind.eq_ignore_ascii_case("id"))
        && !target.is_empty()
        && !target.bytes().any(|byte| {
            byte.is_ascii_whitespace() || byte.is_ascii_control() || b"/?#\\".contains(&byte)
        })
}

fn auth_methods(access_token: &str) -> Vec<String> {
    #[derive(Deserialize)]
    struct Claims {
        #[serde(default)]
        amr: Vec<String>,
    }
    access_token
        .split('.')
        .nth(1)
        .and_then(|payload| URL_SAFE_NO_PAD.decode(payload).ok())
        .and_then(|payload| serde_json::from_slice::<Claims>(&payload).ok())
        .map_or_else(Vec::new, |claims| claims.amr)
}

fn normalize_req_cnf(raw: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Cnf {
        kid: String,
    }
    let decoded_str = percent_decode_str(raw).decode_utf8().ok()?;
    let normalized_b64: String = decoded_str
        .trim()
        .trim_end_matches('=')
        .chars()
        .map(|c| match c {
            '+' => '-',
            '/' => '_',
            other => other,
        })
        .collect();
    let bytes = URL_SAFE_NO_PAD.decode(&normalized_b64).ok()?;
    let cnf: Cnf = serde_json::from_slice(&bytes).ok()?;
    let json = serde_json::to_vec(&serde_json::json!({ "kid": cnf.kid })).ok()?;
    Some(URL_SAFE_NO_PAD.encode(json))
}

fn load_vault(path: &Path) -> Result<Option<VaultEntry>, AvdError> {
    let metadata = match path.symlink_metadata() {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(AvdError::ReadVault),
    };
    if !metadata.is_file() {
        return Err(AvdError::VaultPermissions);
    }
    #[cfg(unix)]
    if metadata.permissions().mode() & 0o077 != 0 {
        return Err(AvdError::VaultPermissions);
    }
    let file = File::open(path).map_err(|_| AvdError::ReadVault)?;
    let entry: VaultEntry =
        serde_json::from_reader(io::BufReader::new(file)).map_err(|_| AvdError::ReadVault)?;
    if !valid_tenant(&entry.tenant_id) || entry.refresh_token.trim().is_empty() {
        return Err(AvdError::ReadVault);
    }
    Ok(Some(entry))
}

fn write_vault(path: &Path, entry: &VaultEntry) -> Result<(), io::Error> {
    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut directories = fs::DirBuilder::new();
    directories.recursive(true);
    #[cfg(unix)]
    directories.mode(0o700);
    directories.create(directory)?;
    let temporary = directory.join(format!(".rdp-vault-{}.tmp", Uuid::new_v4()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(&temporary)?;
    let result = (|| {
        #[cfg(unix)]
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        serde_json::to_writer(&mut file, entry)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

static AVD_HTTP_CLIENT: LazyLock<Result<Client, ()>> = LazyLock::new(|| {
    Client::builder()
        .redirect(Policy::none())
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|_| ())
});

fn http_client() -> Result<Client, AvdError> {
    AVD_HTTP_CLIENT
        .as_ref()
        .cloned()
        .map_err(|()| AvdError::Client)
}

/// Run AVD HTTP work while the synchronous session registry holds its per-target lock.
pub(crate) fn block_on<T>(
    future: impl Future<Output = Result<T, AvdError>>,
) -> Result<T, AvdError> {
    if let Ok(handle) = runtime::Handle::try_current() {
        // The HTTP API invokes session operations on Tokio's blocking pool.
        return handle.block_on(future);
    }
    runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| AvdError::Client)?
        .block_on(future)
}

pub async fn resolve_avd_rdpw(
    gateway_bearer: &str,
    box_name: &str,
) -> Result<AvdConnectAuth, AvdError> {
    tokio::time::timeout(DISCOVERY_TIMEOUT, resolve_feed(gateway_bearer, box_name))
        .await
        .map_err(|_| AvdError::FeedTimeout)?
}

async fn resolve_feed(gateway_bearer: &str, box_name: &str) -> Result<AvdConnectAuth, AvdError> {
    let client = http_client()?;
    let discovery_url = Url::parse(DISCOVERY).expect("AVD discovery URL is valid");
    let discovery = feed_body(&client, gateway_bearer, &discovery_url, "feed discovery").await?;
    let discovery = decode_text(discovery.as_ref()).ok_or(AvdError::InvalidDiscovery)?;
    let feeds = discover_feeds(&discovery, &discovery_url)?;
    let mut set = tokio::task::JoinSet::new();
    for feed in feeds {
        let client = client.clone();
        let token = gateway_bearer.to_owned();
        let needle = box_name.to_owned();
        set.spawn(async move {
            let workspace = feed_body(&client, &token, &feed, "workspace feed").await?;
            let workspace = decode_text(workspace.as_ref()).ok_or(AvdError::InvalidWorkspace)?;
            find_resource(&workspace, &feed, &needle)
        });
    }
    let mut first_error: Option<AvdError> = None;
    let mut matched_launch_url: Option<Url> = None;
    while let Some(joined) = set.join_next().await {
        match joined {
            Ok(Ok(Some(launch_url))) => {
                matched_launch_url = Some(launch_url);
                set.abort_all();
                break;
            }
            Ok(Ok(None)) => {}
            Ok(Err(error)) => {
                if first_error.is_none() {
                    first_error = Some(error);
                }
            }
            Err(_) => {}
        }
    }
    if let Some(launch_url) = matched_launch_url {
        let launch = feed_body(&client, gateway_bearer, &launch_url, "RDP launch file").await?;
        return parse_launch(launch.as_ref(), gateway_bearer);
    }
    if let Some(error) = first_error {
        return Err(error);
    }
    Err(AvdError::BoxNotFound)
}

async fn feed_body(
    client: &Client,
    token: &str,
    url: &Url,
    stage: &'static str,
) -> Result<impl AsRef<[u8]>, AvdError> {
    let response = client
        .get(url.clone())
        .bearer_auth(token)
        .header("x-ms-user-agent", USER_AGENT)
        .send()
        .await
        .map_err(|err| {
            let err = err.without_url();
            let mut detail = err.to_string();
            let mut src = std::error::Error::source(&err);
            while let Some(cause) = src {
                detail.push_str(": ");
                detail.push_str(&cause.to_string());
                src = cause.source();
            }
            AvdError::FeedRequest { stage, detail }
        })?;
    let status = response.status();
    if !status.is_success() {
        return Err(AvdError::FeedStatus { stage, status });
    }
    response.bytes().await.map_err(|err| AvdError::FeedRequest {
        stage,
        detail: err.without_url().to_string(),
    })
}

fn trusted_url(base: &Url, value: &str) -> Option<Url> {
    let url = base.join(value).ok()?;
    (url.scheme() == "https"
        && url.host_str()?.ends_with(".wvd.microsoft.com")
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none())
    .then_some(url)
}

fn discover_feeds(body: &str, discovery: &Url) -> Result<Vec<Url>, AvdError> {
    let mut feeds = Vec::new();
    let mut add = |value: &str| {
        if let Some(url) = trusted_url(discovery, value)
            && url
                .path()
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .is_some_and(|segment| segment.eq_ignore_ascii_case("webfeed"))
            && !feeds.contains(&url)
        {
            feeds.push(url);
        }
    };
    if body.trim_start().starts_with('<') {
        let doc = Document::parse(body).map_err(|_| AvdError::InvalidDiscovery)?;
        for node in doc.descendants() {
            for attribute in node.attributes() {
                add(attribute.value());
            }
        }
    } else {
        let value: Value = serde_json::from_str(body).map_err(|_| AvdError::InvalidDiscovery)?;
        visit_strings(&value, &mut add);
    }
    Ok(feeds)
}

fn visit_strings(value: &Value, add: &mut impl FnMut(&str)) {
    match value {
        Value::String(value) => add(value),
        Value::Array(values) => values.iter().for_each(|value| visit_strings(value, add)),
        Value::Object(values) => values.values().for_each(|value| visit_strings(value, add)),
        _ => (),
    }
}

fn find_resource(body: &str, feed: &Url, box_name: &str) -> Result<Option<Url>, AvdError> {
    let doc = Document::parse(body).map_err(|_| AvdError::InvalidWorkspace)?;
    Ok(doc
        .descendants()
        .filter(|node| node.tag_name().name() == "Resource")
        .filter(|node| {
            node.attribute("Title")
                .is_some_and(|title| title.eq_ignore_ascii_case(box_name))
        })
        .flat_map(|node| node.descendants())
        .filter(|node| node.tag_name().name() == "ResourceFile")
        .filter_map(|node| node.attribute("URL"))
        .find_map(|value| trusted_url(feed, value)))
}

fn decode_text(bytes: &[u8]) -> Option<std::borrow::Cow<'_, str>> {
    let (bytes, little_endian) = match bytes {
        [0xff, 0xfe, rest @ ..] => (rest, true),
        [0xfe, 0xff, rest @ ..] => (rest, false),
        _ => {
            let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
            return std::str::from_utf8(bytes).ok().map(Into::into);
        }
    };
    let (pairs, remainder) = bytes.as_chunks::<2>();
    if !remainder.is_empty() {
        return None;
    }
    let units = pairs.iter().map(|pair| {
        if little_endian {
            u16::from_le_bytes(*pair)
        } else {
            u16::from_be_bytes(*pair)
        }
    });
    char::decode_utf16(units)
        .collect::<Result<String, _>>()
        .ok()
        .map(Into::into)
}

fn parse_launch(bytes: &[u8], gateway_bearer: &str) -> Result<AvdConnectAuth, AvdError> {
    let launch = decode_text(bytes).ok_or(AvdError::InvalidLaunchFile)?;
    let mut gateway_hostname = None;
    let mut load_balance_info = None;
    let mut target_hostname = None;
    for line in launch.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let Some(value) = rest
            .strip_prefix("s:")
            .map(str::trim)
            .filter(|value| !value.is_empty())
        else {
            continue;
        };
        if key.eq_ignore_ascii_case("gatewayhostname") {
            gateway_hostname = Some(value.to_owned());
        } else if key.eq_ignore_ascii_case("loadbalanceinfo") {
            load_balance_info = Some(value.to_owned());
        } else if key.eq_ignore_ascii_case("full address") {
            target_hostname = Some(value.to_owned());
        }
    }
    Ok(AvdConnectAuth {
        gateway_hostname: gateway_hostname.ok_or(AvdError::InvalidLaunchFile)?,
        gateway_bearer: gateway_bearer.to_owned(),
        load_balance_info: load_balance_info.ok_or(AvdError::InvalidLaunchFile)?,
        target_hostname: target_hostname.ok_or(AvdError::InvalidLaunchFile)?,
        aad_target_token: None,
        rdpw_content: Some(launch.into_owned()),
        username: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_discovery_does_not_follow_untrusted_urls() {
        let discovery = Url::parse(DISCOVERY).unwrap();
        let body = r#"{"feeds":[{"url":"https://malicious.invalid/webfeed"},{"nested":["/api/arm/feeddiscovery/tenants/id/webfeed"]}]}"#;
        let feeds = discover_feeds(body, &discovery).unwrap();
        assert_eq!(
            feeds,
            [discovery
                .join("/api/arm/feeddiscovery/tenants/id/webfeed")
                .unwrap()]
        );
        let xml = r#"
            <Workspace xmlns="urn:workspace">
                <Resource Title="DevBox">
                    <ResourceFile URL="//malicious.invalid/steal.rdpw"/>
                    <ResourceFile URL="connect.rdpw?first=1&amp;second=2"/>
                </Resource>
            </Workspace>"#;
        assert_eq!(
            find_resource(xml, &feeds[0], "devbox").unwrap(),
            Some(feeds[0].join("connect.rdpw?first=1&second=2").unwrap())
        );
    }

    #[test]
    fn launch_file_supports_utf16_and_colons_in_values() {
        let mut launch = vec![0xff, 0xfe];
        launch.extend(
            concat!(
                "gatewayhostname:s:gateway.wvd.microsoft.com\r\n",
                "loadbalanceinfo:s:tsv://MS Terminal Services Plugin.1.box\r\n",
                "full address:s:box.example:3389\r\n"
            )
            .encode_utf16()
            .flat_map(u16::to_le_bytes),
        );
        let auth = parse_launch(&launch, "example-bearer").unwrap();
        assert_eq!(auth.gateway_hostname, "gateway.wvd.microsoft.com");
        assert_eq!(
            auth.load_balance_info,
            "tsv://MS Terminal Services Plugin.1.box"
        );
        assert_eq!(auth.target_hostname, "box.example:3389");
    }

    #[tokio::test]
    async fn freerdp_scope_is_decoded_before_checking_the_token_audience() {
        let vault = RdpTokenVault::new(None);
        let valid =
            "ms-device-service%3A%2F%2Ftermsrv.wvd.microsoft.com%2Fname%2Fbox%2Fuser_impersonation";
        let invalid = "https%3A%2F%2Fexample.com%2F.default";
        assert!(matches!(
            vault.redeem_aad_pop_token(valid, "example-cnf").await,
            Err(AvdError::MissingRefreshToken)
        ));
        assert!(matches!(
            vault.redeem_aad_pop_token(invalid, "example-cnf").await,
            Err(AvdError::InvalidPopScope)
        ));
    }

    #[test]
    fn normalize_req_cnf_accepts_percent_encoded_and_standard_base64() {
        let payload = r#"{"kid":"abc-123_XYZ","xms_ksl":"sw"}"#;
        let standard_b64 = base64::engine::general_purpose::STANDARD.encode(payload);
        let encoded = standard_b64
            .replace('+', "%2B")
            .replace('/', "%2F")
            .replace('=', "%3D");
        let normalized = normalize_req_cnf(&encoded).expect("normalized req_cnf");
        let decoded: serde_json::Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(&normalized).unwrap()).unwrap();
        assert_eq!(decoded, serde_json::json!({ "kid": "abc-123_XYZ" }));
        assert!(normalize_req_cnf("not-valid-base64").is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn imported_credentials_are_private_and_status_survives_reload() {
        let path = std::env::temp_dir().join(format!("rdp-vault-{}.json", Uuid::new_v4()));
        let vault = RdpTokenVault::new(Some(path.clone()));
        let imported = vault
            .import_refresh_token(
                "example.onmicrosoft.com".to_owned(),
                "example-refresh".to_owned(),
            )
            .await
            .unwrap();
        let issued_at = imported.issued_at.unwrap();
        let status = RdpTokenVault::new(Some(path.clone())).status().await;
        let permissions = fs::metadata(&path).unwrap().permissions().mode();
        fs::remove_file(path).unwrap();
        assert_eq!(permissions & 0o777, 0o600);
        let status = serde_json::to_value(status.unwrap()).unwrap();
        assert_eq!(
            status,
            serde_json::json!({
                "hasRefreshToken": true,
                "tenantId": "example.onmicrosoft.com",
                "amr": [],
                "phishingResistant": false,
                "issuedAt": issued_at,
                "lastRefreshedAt": null,
            })
        );
    }
}
