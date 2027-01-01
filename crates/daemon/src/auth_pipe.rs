//! Local FIDO2 OAuth PKCE helpers for Entra `nativeclient` sign-in, which needs neither an
//! external browser nor an open port. @compass embedded-fido2-auth-no-external-browser

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::Url;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::avd::MSRDC_CLIENT_ID;

/// Entra rejects `http://localhost` for the MSRDC client (AADSTS50011), and a sign-in with a
/// device code as well (AADSTS50206).
pub const NATIVECLIENT_REDIRECT_URI: &str =
    "https://login.microsoftonline.com/common/oauth2/nativeclient";
const SIGN_IN_SCOPE: &str = "https://www.wvd.microsoft.com/.default offline_access";
/// Microsoft's own client for Azure. It gets no tokens for AVD (AADSTS65002), and neither it
/// nor the MSRDC client can redeem the other's refresh token, so each has a vault of its own.
/// A tenant that blocks it needs an app of its own.
pub const DEVCENTER_CLIENT_ID: &str = "04b07795-8ddb-461a-bbee-02f9e1bf7b46";
pub const DEVCENTER_SIGN_IN_SCOPE: &str = "https://management.azure.com/.default offline_access";

#[derive(Debug, Clone)]
pub struct PkceSession {
    pub verifier: String,
    pub challenge: String,
    pub state: String,
}

impl PkceSession {
    pub fn generate() -> Self {
        let mut raw = [0u8; 32];
        raw[..16].copy_from_slice(Uuid::new_v4().as_bytes());
        raw[16..].copy_from_slice(Uuid::new_v4().as_bytes());
        let verifier = URL_SAFE_NO_PAD.encode(raw);
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let state = URL_SAFE_NO_PAD.encode(Uuid::new_v4().as_bytes());
        Self {
            verifier,
            challenge,
            state,
        }
    }
}

pub(crate) fn valid_tenant(value: &str) -> bool {
    value.len() <= 253
        && value.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

pub(crate) fn entra_v2_endpoint(tenant_id: &str, operation: &str) -> Result<String, String> {
    if !valid_tenant(tenant_id) {
        return Err("invalid tenantId".to_owned());
    }
    Ok(format!(
        "https://login.microsoftonline.com/{tenant_id}/oauth2/v2.0/{operation}"
    ))
}

pub fn build_authorize_url(
    tenant_id: &str,
    login_hint: Option<&str>,
    pkce: &PkceSession,
) -> Result<String, String> {
    build_authorize_url_for(MSRDC_CLIENT_ID, SIGN_IN_SCOPE, tenant_id, login_hint, pkce)
}

pub fn build_authorize_url_for(
    client_id: &str,
    scope: &str,
    tenant_id: &str,
    login_hint: Option<&str>,
    pkce: &PkceSession,
) -> Result<String, String> {
    build_authorize_url_with_prompt(client_id, scope, tenant_id, login_hint, pkce, None)
}

pub fn build_authorize_url_with_prompt(
    client_id: &str,
    scope: &str,
    tenant_id: &str,
    login_hint: Option<&str>,
    pkce: &PkceSession,
    prompt: Option<&str>,
) -> Result<String, String> {
    let mut url = Url::parse(&entra_v2_endpoint(tenant_id, "authorize")?)
        .map_err(|e| format!("invalid authorize URL: {e}"))?;
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("client_id", client_id);
        q.append_pair("response_type", "code");
        q.append_pair("redirect_uri", NATIVECLIENT_REDIRECT_URI);
        q.append_pair("scope", scope);
        q.append_pair("state", &pkce.state);
        q.append_pair("code_challenge", &pkce.challenge);
        q.append_pair("code_challenge_method", "S256");
        if let Some(hint) = login_hint.map(str::trim).filter(|s| !s.is_empty()) {
            q.append_pair("login_hint", hint);
        }
        if let Some(prompt) = prompt.map(str::trim).filter(|s| !s.is_empty()) {
            q.append_pair("prompt", prompt);
        }
    }
    Ok(url.into())
}

/// Strictly validates a captured `nativeclient` redirect URL and extracts the authorization code.
pub fn parse_nativeclient_redirect(raw_url: &str, expected_state: &str) -> Result<String, String> {
    let url = Url::parse(raw_url).map_err(|e| format!("invalid redirect URL: {e}"))?;
    if url.scheme() != "https"
        || url.host_str() != Some("login.microsoftonline.com")
        || url.path() != "/common/oauth2/nativeclient"
    {
        return Err("redirect URL does not match Entra nativeclient endpoint".to_owned());
    }
    let mut code = None;
    let mut state = None;
    let mut error = None;
    let mut error_desc = None;
    for (k, v) in url.query_pairs() {
        match k.as_ref() {
            "code" => code = Some(v.into_owned()),
            "state" => state = Some(v.into_owned()),
            "error" => error = Some(v.into_owned()),
            "error_description" => error_desc = Some(v.into_owned()),
            _ => {}
        }
    }
    if let Some(err) = error {
        return Err(format!(
            "Entra sign-in returned error '{err}': {}",
            error_desc.unwrap_or_default()
        ));
    }
    if state.as_deref() != Some(expected_state) {
        return Err("OAuth state mismatch on nativeclient redirect".to_owned());
    }
    code.filter(|c| !c.trim().is_empty())
        .ok_or_else(|| "missing authorization code on nativeclient redirect".to_owned())
}

#[derive(Deserialize)]
pub(crate) struct OAuthError {
    error: Option<String>,
    #[serde(default)]
    error_codes: Vec<u32>,
    suberror: Option<String>,
    error_description: Option<String>,
}

impl OAuthError {
    pub(crate) fn refresh_rejection(&self, scope_label: &str) -> Option<String> {
        let error = self.error.as_deref();
        let suberror = self.suberror.as_deref();
        let description = self.error_description.as_deref();
        (matches!(error, Some("invalid_grant" | "interaction_required"))
            || suberror == Some("token_expired")
            || self.error_codes.iter().copied().any(actionable_aadsts_code)
            || aadsts_code_from_description(description).is_some_and(actionable_aadsts_code))
        .then(|| {
            format_entra_oauth_error(scope_label, error, &self.error_codes, suberror, description)
        })
    }
}

fn actionable_aadsts_code(code: u32) -> bool {
    matches!(code, 70043 | 50076 | 50079 | 53003 | 70008 | 700082)
}

fn aadsts_code_from_description(description: Option<&str>) -> Option<u32> {
    // Extract only the numeric identifier; Entra's prose can contain account details.
    description?
        .trim_start()
        .strip_prefix("AADSTS")?
        .split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()
}

pub(crate) fn format_entra_oauth_error(
    scope_label: &str,
    error: Option<&str>,
    error_codes: &[u32],
    suberror: Option<&str>,
    description: Option<&str>,
) -> String {
    let code = if suberror == Some("token_expired") || error_codes.contains(&70043) {
        Some(70043)
    } else {
        error_codes
            .iter()
            .copied()
            .find(|&code| actionable_aadsts_code(code))
            .or_else(|| aadsts_code_from_description(description))
            .or_else(|| error_codes.first().copied())
    };
    match code {
        Some(70043) => format!(
            "{scope_label} sign-in expired (Conditional Access sign-in frequency limit, AADSTS70043) — sign in again with FIDO2"
        ),
        Some(code @ (50076 | 50079)) => {
            format!("{scope_label} requires fresh MFA (AADSTS{code}) — sign in again with FIDO2")
        }
        Some(53003) => format!("{scope_label} blocked by Conditional Access (AADSTS53003)"),
        Some(code @ (70008 | 700082)) => {
            format!("{scope_label} refresh token expired (AADSTS{code}) — sign in again with FIDO2")
        }
        Some(code) if error == Some("invalid_grant") => format!(
            "{scope_label} sign-in rejected by Entra (AADSTS{code}) — sign in again with FIDO2"
        ),
        _ => format!("{scope_label} sign-in rejected by Entra — sign in again with FIDO2"),
    }
}

pub(crate) fn unix_time_ms() -> Option<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| u64::try_from(duration.as_millis()).ok())
}

#[derive(Deserialize)]
struct TokenExchangeResponse {
    refresh_token: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

/// Exchanges a captured authorization code + PKCE verifier for a rotating MSRDC refresh token.
pub async fn exchange_code_for_refresh_token(
    tenant_id: &str,
    code: &str,
    pkce_verifier: &str,
) -> Result<String, String> {
    exchange_code_for_refresh_token_for(
        MSRDC_CLIENT_ID,
        SIGN_IN_SCOPE,
        tenant_id,
        code,
        pkce_verifier,
    )
    .await
}

/// Exchanges a captured authorization code and verifier for the configured application's refresh token.
pub async fn exchange_code_for_refresh_token_for(
    client_id: &str,
    scope: &str,
    tenant_id: &str,
    code: &str,
    pkce_verifier: &str,
) -> Result<String, String> {
    let endpoint = entra_v2_endpoint(tenant_id, "token")?;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;
    let resp = client
        .post(endpoint)
        .form(&[
            ("client_id", client_id),
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", NATIVECLIENT_REDIRECT_URI),
            ("code_verifier", pkce_verifier),
            ("scope", scope),
        ])
        .send()
        .await
        .map_err(|e| format!("token exchange request failed: {e}"))?;
    let body: TokenExchangeResponse = resp
        .json()
        .await
        .map_err(|e| format!("invalid token exchange JSON: {e}"))?;
    if let Some(err) = body.error {
        return Err(format!(
            "Entra token exchange failed ({err}): {}",
            body.error_description.unwrap_or_default()
        ));
    }
    body.refresh_token
        .filter(|rt| !rt.trim().is_empty())
        .ok_or_else(|| "Entra did not return a refresh_token".to_owned())
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_authorize_url_and_redirect_validation() {
        let pkce = PkceSession::generate();
        let url = build_authorize_url("contoso.onmicrosoft.com", Some("alice@contoso.com"), &pkce)
            .unwrap();
        assert!(url.contains("code_challenge_method=S256"));
        assert!(url.contains("nativeclient"));
        assert!(url.contains("alice%40contoso.com"));

        let good = format!(
            "{NATIVECLIENT_REDIRECT_URI}?code=AUTH_CODE_123&state={}",
            pkce.state
        );
        assert_eq!(
            parse_nativeclient_redirect(&good, &pkce.state).unwrap(),
            "AUTH_CODE_123"
        );

        // Wrong state must be rejected.
        let bad_state = format!("{NATIVECLIENT_REDIRECT_URI}?code=AUTH_CODE_123&state=wrong");
        assert!(parse_nativeclient_redirect(&bad_state, &pkce.state).is_err());

        // Wrong host must be rejected.
        let bad_host = format!(
            "https://evil.example/common/oauth2/nativeclient?code=X&state={}",
            pkce.state
        );
        assert!(parse_nativeclient_redirect(&bad_host, &pkce.state).is_err());
    }

    #[test]
    fn devcenter_authorize_url_targets_the_arm_scope_and_client() {
        let url = build_authorize_url_for(
            DEVCENTER_CLIENT_ID,
            DEVCENTER_SIGN_IN_SCOPE,
            "contoso.onmicrosoft.com",
            None,
            &PkceSession::generate(),
        )
        .unwrap();
        let url = Url::parse(&url).unwrap();
        let query: std::collections::HashMap<_, _> = url.query_pairs().collect();
        assert_eq!(query["client_id"], "04b07795-8ddb-461a-bbee-02f9e1bf7b46");
        assert_eq!(
            query["scope"],
            "https://management.azure.com/.default offline_access"
        );
        assert!(!query.contains_key("prompt"));
    }

    #[test]
    fn authorize_url_supports_silent_sign_in() {
        let pkce = PkceSession::generate();
        for (prompt, expected) in [
            ("none", Some("none")),
            (" none ", Some("none")),
            (" ", None),
        ] {
            let url = build_authorize_url_with_prompt(
                DEVCENTER_CLIENT_ID,
                DEVCENTER_SIGN_IN_SCOPE,
                "contoso.onmicrosoft.com",
                None,
                &pkce,
                Some(prompt),
            )
            .unwrap();
            let url = Url::parse(&url).unwrap();
            let actual = url
                .query_pairs()
                .find_map(|(key, value)| (key == "prompt").then_some(value));
            assert_eq!(actual.as_deref(), expected);
        }
    }

    #[test]
    fn entra_sign_in_frequency_expiry_omits_account_details() {
        for (codes, suberror) in [(&[70043][..], None), (&[][..], Some("token_expired"))] {
            assert_eq!(
                format_entra_oauth_error(
                    "RDP",
                    Some("invalid_grant"),
                    codes,
                    suberror,
                    Some("The session for alice@contoso.com expired."),
                ),
                "RDP sign-in expired (Conditional Access sign-in frequency limit, AADSTS70043) — sign in again with FIDO2",
            );
        }
    }
}
