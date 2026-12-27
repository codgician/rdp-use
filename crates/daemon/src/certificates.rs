//! Server certificates a person has confirmed, and those waiting for a person.
//! @compass person-confirms-server-certificate

use std::{
    collections::HashMap,
    fs::File,
    io::{self, BufReader},
    path::PathBuf,
    sync::{Mutex, MutexGuard, PoisonError},
};

use rdp_use_protocol::CanonicalTarget;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::{auth_pipe::unix_time_ms, private_file::write_private_json};

/// A certificate that stopped a connection because no person has confirmed it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct PendingCertificate {
    pub target_id: CanonicalTarget,
    pub sha256: String,
    /// The different certificate a person confirmed for this server earlier.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub confirmed_sha256: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfirmedCertificate {
    sha256: String,
    confirmed_at_ms: Option<u64>,
}

#[derive(Default)]
struct State {
    confirmed: HashMap<CanonicalTarget, ConfirmedCertificate>,
    pending: HashMap<CanonicalTarget, String>,
}

pub(crate) struct CertificateStore {
    /// Without a path, confirmations last as long as the daemon.
    path: Option<PathBuf>,
    state: Mutex<State>,
}

impl CertificateStore {
    pub(crate) fn new(path: Option<PathBuf>) -> Self {
        Self {
            path,
            state: Mutex::default(),
        }
    }

    pub(crate) fn confirmed(&self, target: &CanonicalTarget) -> io::Result<Option<String>> {
        Ok(self
            .load()?
            .confirmed
            .get(target)
            .map(|certificate| certificate.sha256.clone()))
    }

    /// Notes that `target` presented a certificate a person has to confirm.
    pub(crate) fn hold(
        &self,
        target: &CanonicalTarget,
        sha256: String,
    ) -> io::Result<PendingCertificate> {
        let mut state = self.load()?;
        state.pending.insert(target.clone(), sha256.clone());
        Ok(pending(&state, target, sha256))
    }

    pub(crate) fn pending(&self) -> io::Result<Vec<PendingCertificate>> {
        let state = self.load()?;
        let mut waiting: Vec<_> = state
            .pending
            .iter()
            .map(|(target, sha256)| pending(&state, target, sha256.clone()))
            .collect();
        waiting
            .sort_unstable_by(|left, right| left.target_id.as_str().cmp(right.target_id.as_str()));
        Ok(waiting)
    }

    /// Confirms exactly the certificate the person was shown. Returns `false` when
    /// that one is not waiting, as when the server has presented another since.
    pub(crate) fn confirm(&self, target: &CanonicalTarget, sha256: &str) -> io::Result<bool> {
        let mut state = self.load()?;
        if state.pending.get(target).map(String::as_str) != Some(sha256) {
            return Ok(false);
        }
        state.confirmed.insert(
            target.clone(),
            ConfirmedCertificate {
                sha256: sha256.to_owned(),
                confirmed_at_ms: unix_time_ms(),
            },
        );
        if let Some(path) = &self.path {
            write_private_json(path, &state.confirmed)?;
        }
        state.pending.remove(target);
        Ok(true)
    }

    fn load(&self) -> io::Result<MutexGuard<'_, State>> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(path) = &self.path {
            state.confirmed = match File::open(path) {
                Ok(file) => serde_json::from_reader(BufReader::new(file))?,
                Err(error) if error.kind() == io::ErrorKind::NotFound => HashMap::new(),
                Err(error) => return Err(error),
            };
        }
        Ok(state)
    }
}

fn pending(state: &State, target: &CanonicalTarget, sha256: String) -> PendingCertificate {
    PendingCertificate {
        target_id: target.clone(),
        sha256,
        confirmed_sha256: state
            .confirmed
            .get(target)
            .map(|certificate| certificate.sha256.clone()),
    }
}

/// Reads a SHA-256 fingerprint, with optional colons and `sha256:` prefix, as lowercase hex.
pub(crate) fn parse_sha256(value: &str) -> Option<String> {
    let digits = value
        .get(..7)
        .filter(|prefix| prefix.eq_ignore_ascii_case("sha256:"))
        .map_or(value, |_| &value[7..]);
    let hex: String = digits
        .chars()
        .filter(|&c| c != ':')
        .map(|c| c.to_ascii_lowercase())
        .collect();
    (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())).then_some(hex)
}
