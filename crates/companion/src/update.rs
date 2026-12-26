use std::{
    fs,
    path::{Path, PathBuf},
};

use rdp_use_protocol::dvc::{DvcErrorCode, DvcPayload};
use serde_json::json;

use crate::files::sha256_file;

/// Manages verified self-update from the dedicated read-only RDP release drive.
/// Never accepts caller-supplied URLs or paths; verifies exact byte size and SHA-256
/// before replacing the active binary and preserves a rollback copy.
#[derive(Debug, Clone)]
pub struct UpdateConfig {
    pub release_artifact: PathBuf,
    pub install_dir: PathBuf,
    pub active_binary_name: String,
}

impl UpdateConfig {
    pub fn active_path(&self) -> PathBuf {
        self.install_dir.join(&self.active_binary_name)
    }

    pub fn previous_path(&self) -> PathBuf {
        self.install_dir
            .join(format!("{}.previous", self.active_binary_name))
    }
}

pub fn activate_update(
    cfg: &UpdateConfig,
    expected_sha256: &str,
    expected_bytes: u64,
    is_busy: bool,
    simulate_handoff_failure: bool,
) -> DvcPayload {
    if is_busy {
        return err(
            DvcErrorCode::Busy,
            "cannot activate companion update while commands or terminals are active",
        );
    }
    let meta = match fs::metadata(&cfg.release_artifact) {
        Ok(m) => m,
        Err(e) => {
            return err(
                DvcErrorCode::NotFound,
                format!("release drive artifact unavailable: {e}"),
            );
        }
    };
    if meta.len() != expected_bytes {
        return err(
            DvcErrorCode::DigestMismatch,
            format!(
                "artifact size mismatch: expected {expected_bytes} bytes, got {}",
                meta.len()
            ),
        );
    }
    let actual_sha = match sha256_file(&cfg.release_artifact) {
        Ok(d) => d,
        Err(e) => return err(DvcErrorCode::IoError, format!("hash failed: {e}")),
    };
    let expected_lower = expected_sha256.to_ascii_lowercase();
    if actual_sha != expected_lower {
        return err(
            DvcErrorCode::DigestMismatch,
            format!("artifact SHA-256 mismatch: expected {expected_lower}, got {actual_sha}"),
        );
    }

    if let Err(e) = fs::create_dir_all(&cfg.install_dir) {
        return err(
            DvcErrorCode::IoError,
            format!("cannot create install dir: {e}"),
        );
    }
    let staged = cfg
        .install_dir
        .join(format!("{}.staged", cfg.active_binary_name));
    if let Err(e) = fs::copy(&cfg.release_artifact, &staged) {
        return err(DvcErrorCode::IoError, format!("staging copy failed: {e}"));
    }

    // Re-verify staged copy before swapping to guard against mid-copy corruption.
    match sha256_file(&staged) {
        Ok(staged_sha) if staged_sha == expected_lower => {}
        _ => {
            let _ = fs::remove_file(&staged);
            return err(
                DvcErrorCode::DigestMismatch,
                "staged artifact digest mismatch",
            );
        }
    }

    let active = cfg.active_path();
    let previous = cfg.previous_path();
    let had_previous = active.exists();
    if had_previous {
        let _ = fs::remove_file(&previous);
        if let Err(e) = fs::rename(&active, &previous) {
            let _ = fs::remove_file(&staged);
            return err(DvcErrorCode::IoError, format!("backup failed: {e}"));
        }
    }
    if let Err(e) = fs::rename(&staged, &active) {
        let _ = fs::remove_file(&staged);
        if had_previous {
            let _ = fs::rename(&previous, &active);
        }
        return err(
            DvcErrorCode::IoError,
            format!("activation rename failed: {e}"),
        );
    }

    if simulate_handoff_failure {
        let _ = rollback_to_previous(&active, &previous, had_previous);
        return err(
            DvcErrorCode::Internal,
            "replacement handoff failed; restored previous verified install",
        );
    }

    DvcPayload::Ok {
        result: json!({
            "activated": true,
            "sha256": actual_sha,
            "bytes": expected_bytes,
            "previousPreserved": had_previous,
        }),
    }
}

fn rollback_to_previous(active: &Path, previous: &Path, had_previous: bool) -> std::io::Result<()> {
    let _ = fs::remove_file(active);
    if had_previous && previous.exists() {
        fs::rename(previous, active)?;
    }
    Ok(())
}

fn err(code: DvcErrorCode, message: impl Into<String>) -> DvcPayload {
    DvcPayload::Error {
        code,
        message: message.into(),
    }
}
