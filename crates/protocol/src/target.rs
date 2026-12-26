use std::{
    fmt,
    net::{Ipv4Addr, Ipv6Addr},
    str::FromStr,
};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use ts_rs::TS;

const DIRECT_PREFIX: &str = "direct-rdp://";
const AVD_PREFIX: &str = "avd-devbox://";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "kebab-case")]
pub enum TargetProvider {
    DirectRdp,
    AvdDevbox,
}

/// A validated provider-qualified target ID, kept in canonical form.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(try_from = "String")]
#[ts(as = "String")]
pub struct CanonicalTarget(String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum TargetError {
    #[error("target must start with direct-rdp:// or avd-devbox://")]
    UnsupportedProvider,
    #[error(
        "direct RDP target must be a hostname or IP address with a nonzero port (bracket IPv6 addresses)"
    )]
    InvalidDirectEndpoint,
    #[error("AVD Dev Box target must contain nonempty slash-separated identifier components")]
    InvalidAvdIdentifier,
}

impl CanonicalTarget {
    pub fn parse(value: &str) -> Result<Self, TargetError> {
        if let Some(endpoint) = value.strip_prefix(DIRECT_PREFIX) {
            let (host, port) =
                split_endpoint(endpoint).ok_or(TargetError::InvalidDirectEndpoint)?;
            let id = if let Some(host) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
                let address: Ipv6Addr = host
                    .parse()
                    .map_err(|_| TargetError::InvalidDirectEndpoint)?;
                format!("{DIRECT_PREFIX}[{address}]:{port}")
            } else if let Ok(address) = host.parse::<Ipv4Addr>() {
                format!("{DIRECT_PREFIX}{address}:{port}")
            } else if let Some(host) = dns_name(host) {
                let mut id = format!("{DIRECT_PREFIX}{host}:{port}");
                id.make_ascii_lowercase();
                id
            } else {
                return Err(TargetError::InvalidDirectEndpoint);
            };
            return Ok(Self(id));
        }

        if let Some(identifier) = value.strip_prefix(AVD_PREFIX) {
            if identifier.split('/').all(|part| {
                !part.is_empty()
                    && !matches!(part, "." | "..")
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._~-".contains(&b))
            }) {
                return Ok(Self(value.to_owned()));
            }
            return Err(TargetError::InvalidAvdIdentifier);
        }

        Err(TargetError::UnsupportedProvider)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn provider(&self) -> TargetProvider {
        if self.0.starts_with(DIRECT_PREFIX) {
            TargetProvider::DirectRdp
        } else {
            TargetProvider::AvdDevbox
        }
    }

    /// An unbracketed host and numeric port, present only for direct RDP targets.
    pub fn direct_rdp_endpoint(&self) -> Option<(&str, u16)> {
        let (host, port) = split_endpoint(self.0.strip_prefix(DIRECT_PREFIX)?)?;
        let host = host
            .strip_prefix('[')
            .and_then(|host| host.strip_suffix(']'))
            .unwrap_or(host);
        Some((host, port))
    }
}

impl fmt::Display for CanonicalTarget {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for CanonicalTarget {
    type Err = TargetError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::parse(value)
    }
}

impl TryFrom<String> for CanonicalTarget {
    type Error = TargetError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

fn split_endpoint(endpoint: &str) -> Option<(&str, u16)> {
    let (host, port) = endpoint.rsplit_once(':')?;
    if !port.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let port: u16 = port.parse().ok()?;
    (port != 0).then_some((host, port))
}

fn dns_name(host: &str) -> Option<&str> {
    let name = host.strip_suffix('.').unwrap_or(host);
    // Reject noncanonical numeric addresses such as 127.1, which some resolvers
    // interpret as IPv4 even though they would otherwise look like DNS names.
    if name.len() > 253 || name.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return None;
    }
    name.split('.')
        .all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
        .then_some(name)
}
