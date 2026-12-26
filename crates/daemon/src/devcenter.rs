//! Azure Dev Center REST client for Dev Box discovery and lifecycle management.
//!
//! Dev Center uses its own Entra credentials, separate from the host RDP token vault.

use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};

use reqwest::{Client, StatusCode, Url, redirect::Policy};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;
use tokio::task::JoinSet;
use ts_rs::TS;
use uuid::Uuid;

use crate::auth_pipe::{
    DEVCENTER_CLIENT_ID, OAuthError, entra_v2_endpoint, unix_time_ms, valid_tenant,
};

const DEVCENTER_API_VERSION: &str = "2024-02-01";
const ARM_RESOURCE: &str = "https://management.azure.com";
const DEVCENTER_RESOURCE: &str = "https://devcenter.azure.com";
const RESOURCE_GRAPH_URL: &str = "https://management.azure.com/providers/Microsoft.ResourceGraph/resources?api-version=2022-10-01";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const TOKEN_SKEW: Duration = Duration::from_secs(60);
const PROJECT_TTL: Duration = Duration::from_secs(5 * 60);
const WRITE_VAULT_ERROR: &str = "could not save the Dev Center token vault";
pub(crate) const INVALID_IMPORT: &str =
    "tenantId must be an Entra tenant ID or domain, and refreshToken must not be empty";

#[derive(Debug, Error)]
pub enum DevCenterError {
    #[error("Dev Center sign-in required — sign in with FIDO2")]
    AuthRequired,
    #[error("{0}")]
    RefreshRejected(String),
    #[error("{0}")]
    Vault(String),
    #[error("{0}")]
    Operation(String),
}

impl From<String> for DevCenterError {
    fn from(message: String) -> Self {
        Self::Operation(message)
    }
}

#[derive(Debug, Default, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct DevCenterAuthStatus {
    pub has_refresh_token: bool,
    pub tenant_id: Option<String>,
    /// Unix time in milliseconds when the credentials were imported.
    #[ts(type = "number | null")]
    pub issued_at: Option<u64>,
    /// Unix time in milliseconds of the last successful token redemption.
    #[ts(type = "number | null")]
    pub last_refreshed_at: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct DevBoxProject {
    pub name: String,
    pub resource_group: String,
    pub dev_center_uri: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct DevBoxPool {
    pub name: String,
    pub location: Option<String>,
    pub os_type: Option<String>,
    pub hibernate_support: Option<String>,
    pub health_status: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct DevBoxSummary {
    pub name: String,
    pub project_name: String,
    pub pool_name: Option<String>,
    pub power_state: Option<String>,
    pub provisioning_state: Option<String>,
    pub os_type: Option<String>,
    pub location: Option<String>,
    pub dev_center_uri: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
pub enum PowerAction {
    Start,
    Stop,
    Hibernate,
}

impl PowerAction {
    fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Stop => "stop",
            Self::Hibernate => "hibernate",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DevBoxOperationResult {
    pub name: String,
    pub project_name: String,
    pub action: String,
    pub http_status: u16,
    pub operation_location: Option<String>,
    pub details: Value,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct VaultEntry {
    tenant_id: String,
    refresh_token: String,
    #[serde(default)]
    issued_at: Option<u64>,
    last_refreshed_at: Option<u64>,
}

impl VaultEntry {
    fn status(&self) -> DevCenterAuthStatus {
        DevCenterAuthStatus {
            has_refresh_token: true,
            tenant_id: Some(self.tenant_id.clone()),
            issued_at: self.issued_at,
            last_refreshed_at: self.last_refreshed_at,
        }
    }
}

struct CachedToken {
    access_token: String,
    expires_at: Instant,
}

struct VaultState {
    entry: Result<Option<VaultEntry>, String>,
    access_tokens: HashMap<String, CachedToken>,
    projects: Option<(Instant, Vec<DevBoxProject>)>,
    // Bind queued and in-flight requests to the account that started them.
    generation: u64,
}

impl VaultState {
    fn check_generation(&self, expected_generation: u64) -> Result<(), DevCenterError> {
        if self.generation != expected_generation {
            return Err(DevCenterError::Operation(
                "Dev Center account changed during request; retry".into(),
            ));
        }
        Ok(())
    }

    fn cached_token(&self, resource: &str) -> Option<String> {
        let token = self.access_tokens.get(resource)?;
        (token.expires_at.saturating_duration_since(Instant::now()) > TOKEN_SKEW)
            .then(|| token.access_token.clone())
    }
}

struct VaultInner {
    path: Option<PathBuf>,
    state: Mutex<VaultState>,
    // ARM and Dev Center use the same rotating refresh token.
    redemption: tokio::sync::Mutex<()>,
}

pub struct DevCenterVault {
    inner: Arc<VaultInner>,
}

impl DevCenterVault {
    pub fn new(path: Option<PathBuf>) -> Self {
        let entry = path.as_deref().map_or(Ok(None), load_vault);
        Self {
            inner: Arc::new(VaultInner {
                path,
                state: Mutex::new(VaultState {
                    entry,
                    access_tokens: HashMap::new(),
                    projects: None,
                    generation: 0,
                }),
                redemption: tokio::sync::Mutex::new(()),
            }),
        }
    }

    pub fn status(&self) -> Result<DevCenterAuthStatus, DevCenterError> {
        let state = self.inner.state.lock().unwrap();
        let entry = state
            .entry
            .as_ref()
            .map_err(|err| DevCenterError::Vault(err.clone()))?;
        Ok(entry
            .as_ref()
            .map_or_else(DevCenterAuthStatus::default, VaultEntry::status))
    }

    pub fn import_refresh_token(
        &self,
        tenant_id: String,
        refresh_token: String,
    ) -> Result<DevCenterAuthStatus, String> {
        let tenant_id = trim_owned(tenant_id);
        let refresh_token = trim_owned(refresh_token);
        if !valid_tenant(&tenant_id) || refresh_token.is_empty() {
            return Err(INVALID_IMPORT.to_owned());
        }
        let entry = VaultEntry {
            tenant_id,
            refresh_token,
            issued_at: unix_time_ms(),
            last_refreshed_at: None,
        };
        let mut state = self.inner.state.lock().unwrap();
        self.inner.persist(&entry)?;
        let status = entry.status();
        state.entry = Ok(Some(entry));
        state.access_tokens.clear();
        state.projects = None;
        state.generation += 1;
        Ok(status)
    }

    async fn access_token(
        &self,
        resource: &'static str,
        expected_generation: Option<u64>,
    ) -> Result<String, DevCenterError> {
        let expected_generation = {
            let state = self.inner.state.lock().unwrap();
            let expected_generation = expected_generation.unwrap_or(state.generation);
            state.check_generation(expected_generation)?;
            if let Some(token) = state.cached_token(resource) {
                return Ok(token);
            }
            expected_generation
        };
        // If a caller disconnects during rotation, still save the replacement token.
        let inner = Arc::clone(&self.inner);
        tokio::spawn(async move { inner.redeem(resource, expected_generation).await })
            .await
            .map_err(|e| format!("Dev Center token refresh task failed: {e}"))?
    }

    pub async fn project_list(
        &self,
        force_refresh: bool,
    ) -> Result<Vec<DevBoxProject>, DevCenterError> {
        self.projects(force_refresh, None).await
    }

    async fn projects(
        &self,
        force_refresh: bool,
        expected_generation: Option<u64>,
    ) -> Result<Vec<DevBoxProject>, DevCenterError> {
        let expected_generation = {
            let state = self.inner.state.lock().unwrap();
            let expected_generation = expected_generation.unwrap_or(state.generation);
            state.check_generation(expected_generation)?;
            if !force_refresh
                && let Some((cached_at, projects)) = &state.projects
                && cached_at.elapsed() < PROJECT_TTL
            {
                return Ok(projects.clone());
            }
            expected_generation
        };
        let token = self
            .access_token(ARM_RESOURCE, Some(expected_generation))
            .await?;
        let projects = fetch_projects(&token).await?;
        let mut state = self.inner.state.lock().unwrap();
        state.check_generation(expected_generation)?;
        state.projects = Some((Instant::now(), projects.clone()));
        Ok(projects)
    }

    pub async fn pool_list(
        &self,
        dev_center_uri: &str,
        project_name: &str,
    ) -> Result<Vec<DevBoxPool>, DevCenterError> {
        let base = validate_devcenter_uri(dev_center_uri)?;
        let project = validate_segment("projectName", project_name)?;
        let token = self.access_token(DEVCENTER_RESOURCE, None).await?;
        let endpoint = format!(
            "{}/projects/{project}/pools?api-version={DEVCENTER_API_VERSION}",
            base.as_str().trim_end_matches('/')
        );
        let resp = http_client()?
            .get(endpoint)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| format!("Dev Center pool_list failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!(
                "Dev Center pool_list returned HTTP {}",
                resp.status().as_u16()
            )
            .into());
        }
        let payload: Value = resp
            .json()
            .await
            .map_err(|e| format!("invalid pool_list JSON: {e}"))?;
        Ok(array_field(&payload, "value")
            .iter()
            .filter_map(|item| {
                Some(DevBoxPool {
                    name: item.get("name")?.as_str()?.to_owned(),
                    location: string_field(item, "location"),
                    os_type: string_field(item, "osType"),
                    hibernate_support: string_field(item, "hibernateSupport"),
                    health_status: string_field(item, "healthStatus"),
                })
            })
            .collect())
    }

    pub async fn box_list(
        &self,
        dev_center_uri: Option<&str>,
        project_name: Option<&str>,
        force_refresh: bool,
    ) -> Result<Vec<DevBoxSummary>, DevCenterError> {
        let expected_generation = self.inner.state.lock().unwrap().generation;
        let project = project_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|p| validate_segment("projectName", p))
            .transpose()?;
        let mut boxes = if let Some(uri) = dev_center_uri.map(str::trim).filter(|s| !s.is_empty()) {
            let base = validate_devcenter_uri(uri)?;
            let token = self
                .access_token(DEVCENTER_RESOURCE, Some(expected_generation))
                .await?;
            fetch_boxes(
                base.as_str().trim_end_matches('/'),
                project.as_deref(),
                &token,
            )
            .await?
        } else {
            let (projects, token) = tokio::try_join!(
                self.projects(force_refresh, Some(expected_generation)),
                self.access_token(DEVCENTER_RESOURCE, Some(expected_generation)),
            )?;
            let uris: HashSet<_> = projects.into_iter().map(|p| p.dev_center_uri).collect();
            let mut requests = JoinSet::new();
            let token: Arc<str> = token.into();
            let project: Option<Arc<str>> = project.map(Arc::from);
            for uri in uris {
                let token = Arc::clone(&token);
                let project = project.clone();
                requests.spawn(async move { fetch_boxes(&uri, project.as_deref(), &token).await });
            }
            let mut boxes = Vec::new();
            while let Some(result) = requests.join_next().await {
                boxes.extend(result.map_err(|e| format!("Dev Center box_list task failed: {e}"))??);
            }
            boxes
        };
        boxes.sort_unstable_by(|a, b| {
            (&a.project_name, &a.name, &a.dev_center_uri).cmp(&(
                &b.project_name,
                &b.name,
                &b.dev_center_uri,
            ))
        });
        self.inner
            .state
            .lock()
            .unwrap()
            .check_generation(expected_generation)?;
        Ok(boxes)
    }

    pub async fn box_create(
        &self,
        dev_center_uri: &str,
        project_name: &str,
        name: &str,
        pool_name: &str,
    ) -> Result<DevBoxOperationResult, DevCenterError> {
        let base = validate_devcenter_uri(dev_center_uri)?;
        let project = validate_segment("projectName", project_name)?;
        let box_name = validate_segment("name", name)?;
        let pool = validate_segment("poolName", pool_name)?;
        let token = self.access_token(DEVCENTER_RESOURCE, None).await?;
        let endpoint = format!(
            "{}/projects/{project}/users/me/devboxes/{box_name}?api-version={DEVCENTER_API_VERSION}",
            base.as_str().trim_end_matches('/')
        );
        let resp = http_client()?
            .put(endpoint)
            .bearer_auth(token)
            .json(&json!({ "poolName": pool }))
            .send()
            .await
            .map_err(|e| format!("Dev Center box_create failed: {e}"))?;
        operation_result(resp, box_name, project, "create").await
    }

    pub async fn box_power(
        &self,
        dev_center_uri: &str,
        project_name: &str,
        name: &str,
        action: PowerAction,
    ) -> Result<DevBoxOperationResult, DevCenterError> {
        let base = validate_devcenter_uri(dev_center_uri)?;
        let project = validate_segment("projectName", project_name)?;
        let box_name = validate_segment("name", name)?;
        let action = action.as_str();
        let token = self.access_token(DEVCENTER_RESOURCE, None).await?;
        let endpoint = format!(
            "{}/projects/{project}/users/me/devboxes/{box_name}:{action}?api-version={DEVCENTER_API_VERSION}",
            base.as_str().trim_end_matches('/')
        );
        let resp = http_client()?
            .post(endpoint)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| format!("Dev Center box_power failed: {e}"))?;
        operation_result(resp, box_name, project, action).await
    }
}

fn trim_owned(mut value: String) -> String {
    let leading = value.len() - value.trim_start().len();
    value.truncate(value.trim_end().len());
    value.drain(..leading.min(value.len()));
    value
}

#[derive(Deserialize)]
struct RefreshResponse {
    access_token: String,
    expires_in: u64,
    refresh_token: Option<String>,
}

impl VaultInner {
    fn persist(&self, entry: &VaultEntry) -> Result<(), String> {
        if let Some(path) = &self.path {
            write_vault(path, entry).map_err(|_| WRITE_VAULT_ERROR.to_owned())?;
        }
        Ok(())
    }

    async fn redeem(
        self: Arc<Self>,
        resource: &str,
        expected_generation: u64,
    ) -> Result<String, DevCenterError> {
        let _redemption = self.redemption.lock().await;
        let request = {
            let state = self.state.lock().unwrap();
            state.check_generation(expected_generation)?;
            if let Some(token) = state.cached_token(resource) {
                return Ok(token);
            }
            let entry = state
                .entry
                .as_ref()
                .map_err(|err| DevCenterError::Vault(err.clone()))?
                .as_ref()
                .ok_or(DevCenterError::AuthRequired)?;
            let scope = format!("{resource}/.default offline_access");
            http_client()?
                .post(entra_v2_endpoint(&entry.tenant_id, "token")?)
                .form(&[
                    ("client_id", DEVCENTER_CLIENT_ID),
                    ("grant_type", "refresh_token"),
                    ("refresh_token", entry.refresh_token.as_str()),
                    ("scope", scope.as_str()),
                ])
        };
        let started_at = Instant::now();
        let resp = request
            .send()
            .await
            .map_err(|_| "Entra Dev Center token request failed".to_owned())?;
        if !resp.status().is_success() {
            let status = resp.status();
            if let Some(message) = resp
                .json::<OAuthError>()
                .await
                .ok()
                .and_then(|error| error.refresh_rejection("Dev Center"))
            {
                return Err(DevCenterError::RefreshRejected(message));
            }
            return Err(format!("Entra Dev Center token request returned HTTP {status}").into());
        }
        let response: RefreshResponse = resp
            .json()
            .await
            .map_err(|_| "Entra returned an invalid Dev Center access token response".to_owned())?;
        let expires_at = started_at
            .checked_add(Duration::from_secs(response.expires_in))
            .filter(|expiry| *expiry > Instant::now() && !response.access_token.trim().is_empty())
            .ok_or_else(|| "Entra returned an unusable Dev Center access token".to_owned())?;
        let inner = Arc::clone(&self);
        let resource = resource.to_owned();
        tokio::task::spawn_blocking(move || {
            let mut state = inner.state.lock().unwrap();
            state.check_generation(expected_generation)?;
            let entry = state.entry.as_mut().unwrap().as_mut().unwrap();
            if let Some(rotated) = response.refresh_token.filter(|s| !s.trim().is_empty()) {
                entry.refresh_token = rotated;
            }
            entry.last_refreshed_at = unix_time_ms();
            // Even if persistence fails, the next redemption must use the rotated token.
            inner.persist(entry).map_err(DevCenterError::Vault)?;
            let token = response.access_token.clone();
            state.access_tokens.insert(
                resource,
                CachedToken {
                    access_token: response.access_token,
                    expires_at,
                },
            );
            Ok(token)
        })
        .await
        .map_err(|e| format!("Dev Center vault write task failed: {e}"))?
    }
}

fn http_client() -> Result<&'static Client, DevCenterError> {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Ok(client);
    }
    let client = Client::builder()
        .redirect(Policy::none())
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|e| format!("failed to build HTTP client: {e}"))?;
    Ok(CLIENT.get_or_init(|| client))
}

fn load_vault(path: &Path) -> Result<Option<VaultEntry>, String> {
    const READ_ERROR: &str = "could not read the Dev Center token vault";
    const PERMISSIONS_ERROR: &str = "the Dev Center token vault must be a private regular file";
    let metadata = match path.symlink_metadata() {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(READ_ERROR.to_owned()),
    };
    if !metadata.is_file() {
        return Err(PERMISSIONS_ERROR.to_owned());
    }
    #[cfg(unix)]
    if metadata.permissions().mode() & 0o077 != 0 {
        return Err(PERMISSIONS_ERROR.to_owned());
    }
    let file = File::open(path).map_err(|_| READ_ERROR.to_owned())?;
    let entry: VaultEntry =
        serde_json::from_reader(io::BufReader::new(file)).map_err(|_| READ_ERROR.to_owned())?;
    if !valid_tenant(&entry.tenant_id) || entry.refresh_token.trim().is_empty() {
        return Err(READ_ERROR.to_owned());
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
    let temporary = directory.join(format!(".devcenter-vault-{}.tmp", Uuid::new_v4()));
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

pub fn validate_devcenter_uri(raw: &str) -> Result<Url, String> {
    let url = Url::parse(raw.trim()).map_err(|_| "invalid devCenterUri".to_owned())?;
    if url.scheme() != "https" {
        return Err("devCenterUri must use https".to_owned());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("devCenterUri must not contain credentials".to_owned());
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("devCenterUri must not contain query or fragment".to_owned());
    }
    let host = url
        .host_str()
        .ok_or_else(|| "devCenterUri missing host".to_owned())?;
    if !host.ends_with(".devcenter.azure.com") {
        return Err("devCenterUri host must end with .devcenter.azure.com".to_owned());
    }
    Ok(url)
}

pub fn validate_segment(label: &str, value: &str) -> Result<String, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return Err(format!("{label} must be 1..=128 characters"));
    }
    if trimmed == "." || trimmed.contains("..") {
        return Err(format!("{label} contains invalid path sequence"));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(format!("{label} contains unsupported characters"));
    }
    Ok(trimmed.to_owned())
}

fn array_field<'a>(value: &'a Value, field: &str) -> &'a [Value] {
    value
        .get(field)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn string_field(value: &Value, field: &str) -> Option<String> {
    value.get(field)?.as_str().map(str::to_owned)
}

async fn fetch_projects(token: &str) -> Result<Vec<DevBoxProject>, DevCenterError> {
    let body = json!({
        "query": "resources | where type =~ 'microsoft.devcenter/projects' | project name, resourceGroup, devCenterUri = tostring(properties.devCenterUri) | order by name asc",
        "options": { "$top": 100 }
    });
    let resp = http_client()?
        .post(RESOURCE_GRAPH_URL)
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("Resource Graph request failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("Resource Graph returned HTTP {}", resp.status().as_u16()).into());
    }
    let payload: Value = resp
        .json()
        .await
        .map_err(|e| format!("invalid Resource Graph JSON: {e}"))?;
    Ok(array_field(&payload, "data")
        .iter()
        .filter_map(|row| {
            let name = row.get("name")?.as_str()?;
            let uri = validate_devcenter_uri(row.get("devCenterUri")?.as_str()?).ok()?;
            Some(DevBoxProject {
                name: name.to_owned(),
                resource_group: string_field(row, "resourceGroup").unwrap_or_default(),
                dev_center_uri: uri.as_str().trim_end_matches('/').to_owned(),
            })
        })
        .collect())
}

async fn fetch_boxes(
    uri: &str,
    project: Option<&str>,
    token: &str,
) -> Result<Vec<DevBoxSummary>, DevCenterError> {
    let endpoint = match project {
        Some(project) => format!(
            "{uri}/projects/{project}/users/me/devboxes?api-version={DEVCENTER_API_VERSION}"
        ),
        None => format!("{uri}/users/me/devboxes?api-version={DEVCENTER_API_VERSION}"),
    };
    let resp = http_client()?
        .get(endpoint)
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| format!("Dev Center box_list failed for {uri}: {e}"))?;
    if !resp.status().is_success() {
        if project.is_some() && resp.status() == StatusCode::NOT_FOUND {
            return Ok(Vec::new());
        }
        return Err(format!(
            "Dev Center box_list returned HTTP {} for {uri}",
            resp.status().as_u16()
        )
        .into());
    }
    let payload: Value = resp
        .json()
        .await
        .map_err(|e| format!("invalid box_list JSON: {e}"))?;
    Ok(array_field(&payload, "value")
        .iter()
        .filter_map(|item| {
            Some(DevBoxSummary {
                name: item.get("name")?.as_str()?.to_owned(),
                project_name: item
                    .get("projectName")
                    .and_then(Value::as_str)
                    .or(project)
                    .unwrap_or_default()
                    .to_owned(),
                pool_name: string_field(item, "poolName"),
                power_state: string_field(item, "powerState"),
                provisioning_state: string_field(item, "provisioningState"),
                os_type: string_field(item, "osType"),
                location: string_field(item, "location"),
                dev_center_uri: uri.to_owned(),
            })
        })
        .collect())
}

async fn operation_result(
    resp: reqwest::Response,
    name: String,
    project_name: String,
    action: &str,
) -> Result<DevBoxOperationResult, DevCenterError> {
    let status = resp.status();
    let operation_location = resp
        .headers()
        .get("operation-location")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));
    if !status.is_success() {
        return Err(format!(
            "Dev Center {action} returned HTTP {}: {body}",
            status.as_u16()
        )
        .into());
    }
    Ok(DevBoxOperationResult {
        name,
        project_name,
        action: action.to_owned(),
        http_status: status.as_u16(),
        operation_location,
        details: body,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imported_credentials_are_private_and_status_survives_reload() {
        let path = std::env::temp_dir().join(format!("devcenter-vault-{}.json", Uuid::new_v4()));
        let vault = DevCenterVault::new(Some(path.clone()));
        assert!(!vault.status().unwrap().has_refresh_token);
        let status = vault
            .import_refresh_token(
                " example.onmicrosoft.com ".to_owned(),
                " refresh-token ".to_owned(),
            )
            .unwrap();
        let reloaded = DevCenterVault::new(Some(path.clone())).status().unwrap();
        let stored: Value = serde_json::from_reader(File::open(&path).unwrap()).unwrap();
        #[cfg(unix)]
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        fs::remove_file(path).unwrap();
        #[cfg(unix)]
        assert_eq!(mode, 0o600);
        let issued_at = status.issued_at.unwrap();
        let expected = json!({
            "hasRefreshToken": true,
            "tenantId": "example.onmicrosoft.com",
            "issuedAt": issued_at,
            "lastRefreshedAt": null,
        });
        assert_eq!(serde_json::to_value(status).unwrap(), expected);
        assert_eq!(serde_json::to_value(reloaded).unwrap(), expected);
        assert_eq!(
            stored,
            json!({
                "tenantId": "example.onmicrosoft.com",
                "refreshToken": "refresh-token",
                "issuedAt": issued_at,
                "lastRefreshedAt": null,
            })
        );
    }

    #[test]
    fn status_reports_vault_load_failures() {
        let path = std::env::temp_dir().join(format!("devcenter-vault-{}.json", Uuid::new_v4()));
        DevCenterVault::new(Some(path.clone()))
            .import_refresh_token("example.onmicrosoft.com".into(), "refresh-token".into())
            .unwrap();
        #[cfg(unix)]
        let nonprivate = {
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
            let status = DevCenterVault::new(Some(path.clone())).status();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            status
        };
        fs::write(&path, "{").unwrap();
        let malformed = DevCenterVault::new(Some(path.clone())).status();
        fs::remove_file(path).unwrap();

        #[cfg(unix)]
        assert!(matches!(nonprivate, Err(DevCenterError::Vault(_))));
        assert!(matches!(malformed, Err(DevCenterError::Vault(_))));
    }

    #[tokio::test]
    async fn queued_redemption_cannot_use_an_imported_accounts_token() {
        use std::{future::Future, task::Poll};

        let vault = DevCenterVault::new(None);
        vault
            .import_refresh_token("original.onmicrosoft.com".into(), "original".into())
            .unwrap();
        let redemption = vault.inner.redemption.lock().await;
        let mut token = std::pin::pin!(vault.access_token(ARM_RESOURCE, None));
        std::future::poll_fn(|cx| {
            assert!(token.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;

        vault
            .import_refresh_token("replacement.onmicrosoft.com".into(), "replacement".into())
            .unwrap();
        vault.inner.state.lock().unwrap().access_tokens.insert(
            ARM_RESOURCE.into(),
            CachedToken {
                access_token: "replacement-token".into(),
                expires_at: Instant::now() + TOKEN_SKEW * 2,
            },
        );
        drop(redemption);

        assert!(matches!(
            token.await,
            Err(DevCenterError::Operation(message)) if message == "Dev Center account changed during request; retry"
        ));
    }

    #[tokio::test]
    async fn blank_import_does_not_enable_dev_center_discovery() {
        let vault = DevCenterVault::new(None);
        assert_eq!(
            vault
                .import_refresh_token("example.onmicrosoft.com".to_owned(), " \t ".to_owned())
                .unwrap_err(),
            INVALID_IMPORT,
        );
        assert!(matches!(
            vault.box_list(None, None, true).await,
            Err(DevCenterError::AuthRequired)
        ));
    }

    #[test]
    fn validates_devcenter_uri_strictly() {
        assert!(
            validate_devcenter_uri(
                "https://00000000-0000-0000-0000-000000000000-dc.westus3.devcenter.azure.com/"
            )
            .is_ok()
        );
        assert!(validate_devcenter_uri("http://foo.devcenter.azure.com").is_err());
        assert!(validate_devcenter_uri("https://evil.example.com").is_err());
        assert!(validate_devcenter_uri("https://user@foo.devcenter.azure.com").is_err());
        assert!(validate_devcenter_uri("https://foo.devcenter.azure.com/?a=1").is_err());
    }

    #[test]
    fn validates_path_segments_and_power_actions() {
        assert_eq!(validate_segment("name", "Box-01").unwrap(), "Box-01");
        assert!(validate_segment("name", "../other").is_err());
        assert!(validate_segment("name", "a/b").is_err());
        assert!(validate_segment("name", "").is_err());

        assert_eq!(
            serde_json::from_str::<PowerAction>("\"start\"").unwrap(),
            PowerAction::Start
        );
        assert_eq!(
            serde_json::from_str::<PowerAction>("\"hibernate\"").unwrap(),
            PowerAction::Hibernate
        );
        assert!(serde_json::from_str::<PowerAction>("\"destroy\"").is_err());
    }
}
