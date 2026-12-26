use std::collections::HashMap;

use rdp_use_protocol::dvc::{DvcErrorCode, DvcOp, DvcPayload};
use sha2::{Digest, Sha256};

/// Retains outcomes of non-idempotent guest mutations keyed by `(caller, request_id)`.
/// Exact retries return the retained outcome; conflicting payload reuse is rejected.
#[derive(Default)]
pub struct IdempotencyLedger {
    entries: HashMap<(String, String), (String, DvcPayload)>,
}

pub enum IdempotencyLookup {
    New(String),
    Replay(DvcPayload),
    Conflict,
}

impl IdempotencyLedger {
    pub fn check(&self, caller: &str, request_id: &str, op: &DvcOp) -> IdempotencyLookup {
        let fingerprint = op_fingerprint(op);
        match self
            .entries
            .get(&(caller.to_owned(), request_id.to_owned()))
        {
            None => IdempotencyLookup::New(fingerprint),
            Some((saved_fp, payload)) if saved_fp == &fingerprint => {
                IdempotencyLookup::Replay(payload.clone())
            }
            Some(_) => IdempotencyLookup::Conflict,
        }
    }

    pub fn record(
        &mut self,
        caller: &str,
        request_id: &str,
        fingerprint: String,
        payload: DvcPayload,
    ) {
        self.entries.insert(
            (caller.to_owned(), request_id.to_owned()),
            (fingerprint, payload),
        );
    }
}

pub fn conflict_payload() -> DvcPayload {
    DvcPayload::Error {
        code: DvcErrorCode::RequestIdConflict,
        message: "requestId was already used with different arguments".to_owned(),
    }
}

fn op_fingerprint(op: &DvcOp) -> String {
    let bytes = serde_json::to_vec(op).unwrap_or_default();
    let digest = Sha256::digest(bytes);
    hex_lower(&digest)
}

pub(crate) fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}
