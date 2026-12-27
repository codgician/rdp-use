//! Exports Rust API contracts as TypeScript definitions into
//! `apps/viewer/src/generated/`.
//!
//! Invoked explicitly via `just gen-types` (never during normal `cargo test`,
//! keeping `cargo test` and Nix sandbox builds strictly read-only).

use std::{fs, path::PathBuf};

use rdp_use_protocol::{
    ActionResult, ActionStatus, BatchOutcome, CanonicalTarget, ClickPoint, ClipboardReadResponse,
    ClipboardWriteRequest, ClipboardWriteResponse, DesktopInputRequest, DesktopInputResponse,
    DesktopObserveRequest, DesktopObserveResponse, InputAction, InputPath, MouseButton,
    PayloadStatus, RecordingDetail, Rect, SessionState, SessionSummary, TargetProvider,
    TrajectoryEvent, TrajectoryMetadata, TrajectoryPayload,
    ipc::{AvdConnectAuth, DirectRdpAuth},
};
use ts_rs::TS;

use crate::{
    avd::VaultStatus,
    certificates::PendingCertificate,
    devcenter::{DevBoxPool, DevBoxProject, DevBoxSummary, DevCenterAuthStatus, PowerAction},
    server::{
        AuthLoginRequest, AuthLoginResponse, AuthLoginScope, ConfirmCertificateRequest,
        ConnectProgressResponse, DevBoxListRequest, DevBoxPowerRequest, ObserveRequest,
        SessionConflict, StreamFrame,
    },
    session::{ConnectProgress, ConnectStage, OpenSessionRequest},
};

#[test]
#[ignore = "run explicitly via `just gen-types` to regenerate Viewer TS contracts"]
fn export_ts_bindings() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let out_dir = manifest_dir
        .join("../../apps/viewer/src/generated")
        .canonicalize()
        .unwrap_or_else(|_| manifest_dir.join("../../apps/viewer/src/generated"));

    if out_dir.exists() {
        for entry in fs::read_dir(&out_dir).expect("read generated dir") {
            let path = entry.expect("dir entry").path();
            if path.extension().is_some_and(|ext| ext == "ts") {
                fs::remove_file(path).expect("remove stale generated file");
            }
        }
    } else {
        fs::create_dir_all(&out_dir).expect("create generated dir");
    }

    // Export every Viewer-facing HTTP/WebSocket contract type.
    ActionResult::export_all_to(&out_dir).unwrap();
    ActionStatus::export_all_to(&out_dir).unwrap();
    AuthLoginRequest::export_all_to(&out_dir).unwrap();
    AuthLoginResponse::export_all_to(&out_dir).unwrap();
    AuthLoginScope::export_all_to(&out_dir).unwrap();
    AvdConnectAuth::export_all_to(&out_dir).unwrap();
    BatchOutcome::export_all_to(&out_dir).unwrap();
    CanonicalTarget::export_all_to(&out_dir).unwrap();
    ClickPoint::export_all_to(&out_dir).unwrap();
    ClipboardReadResponse::export_all_to(&out_dir).unwrap();
    ClipboardWriteRequest::export_all_to(&out_dir).unwrap();
    ClipboardWriteResponse::export_all_to(&out_dir).unwrap();
    ConfirmCertificateRequest::export_all_to(&out_dir).unwrap();
    DesktopInputRequest::export_all_to(&out_dir).unwrap();
    DesktopInputResponse::export_all_to(&out_dir).unwrap();
    DesktopObserveRequest::export_all_to(&out_dir).unwrap();
    DesktopObserveResponse::export_all_to(&out_dir).unwrap();
    DevBoxListRequest::export_all_to(&out_dir).unwrap();
    DevBoxPool::export_all_to(&out_dir).unwrap();
    DevBoxPowerRequest::export_all_to(&out_dir).unwrap();
    DevBoxProject::export_all_to(&out_dir).unwrap();
    DevBoxSummary::export_all_to(&out_dir).unwrap();
    DevCenterAuthStatus::export_all_to(&out_dir).unwrap();
    DirectRdpAuth::export_all_to(&out_dir).unwrap();
    InputAction::export_all_to(&out_dir).unwrap();
    InputPath::export_all_to(&out_dir).unwrap();
    MouseButton::export_all_to(&out_dir).unwrap();
    ObserveRequest::export_all_to(&out_dir).unwrap();
    ConnectProgress::export_all_to(&out_dir).unwrap();
    ConnectProgressResponse::export_all_to(&out_dir).unwrap();
    ConnectStage::export_all_to(&out_dir).unwrap();
    OpenSessionRequest::export_all_to(&out_dir).unwrap();
    PayloadStatus::export_all_to(&out_dir).unwrap();
    PendingCertificate::export_all_to(&out_dir).unwrap();
    PowerAction::export_all_to(&out_dir).unwrap();
    RecordingDetail::export_all_to(&out_dir).unwrap();
    Rect::export_all_to(&out_dir).unwrap();
    SessionConflict::export_all_to(&out_dir).unwrap();
    SessionState::export_all_to(&out_dir).unwrap();
    SessionSummary::export_all_to(&out_dir).unwrap();
    StreamFrame::export_all_to(&out_dir).unwrap();
    TargetProvider::export_all_to(&out_dir).unwrap();
    TrajectoryEvent::export_all_to(&out_dir).unwrap();
    TrajectoryMetadata::export_all_to(&out_dir).unwrap();
    TrajectoryPayload::export_all_to(&out_dir).unwrap();
    VaultStatus::export_all_to(&out_dir).unwrap();

    // Generate deterministic barrel index.ts.
    let mut names: Vec<String> = fs::read_dir(&out_dir)
        .expect("read generated dir")
        .filter_map(|e| {
            let path = e.ok()?.path();
            if path.extension().is_some_and(|ext| ext == "ts") {
                let stem = path.file_stem()?.to_str()?.to_string();
                if stem != "index" {
                    return Some(stem);
                }
            }
            None
        })
        .collect();
    names.sort();

    let mut barrel = String::from(
        "// This file is generated from Rust types via `just gen-types`. Do not edit manually.\n\n",
    );
    for name in names {
        barrel.push_str(&format!("export type {{ {name} }} from \"./{name}\";\n"));
    }
    fs::write(out_dir.join("index.ts"), barrel).expect("write generated index.ts");
}
