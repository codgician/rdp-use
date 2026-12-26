pub mod commands;
pub mod files;
pub mod idempotency;
pub mod sensing;
pub mod terminals;
pub mod tunnel;
#[cfg(windows)]
pub mod uia;
pub mod update;
#[cfg(windows)]
pub mod win32;

use std::collections::HashMap;

use rdp_use_protocol::dvc::{
    DVC_CHANNEL_CONTROL, DVC_CHANNEL_MAINTENANCE, DVC_CHANNEL_TUNNEL, DVC_PROTOCOL_VERSION,
    DvcErrorCode, DvcOp, DvcPayload, DvcRequest, DvcResponse, validate_request,
};
use serde_json::json;

use crate::{
    commands::{CommandManager, CommandSpec},
    files::FileService,
    idempotency::{IdempotencyLedger, IdempotencyLookup, conflict_payload},
    terminals::TerminalManager,
    tunnel::TunnelManager,
    update::{UpdateConfig, activate_update},
};

pub const COMPANION_VERSION: &str = env!("CARGO_PKG_VERSION");

pub struct CompanionCore {
    default_epoch: u64,
    channel_epochs: HashMap<&'static str, u64>,
    idempotency: IdempotencyLedger,
    files: FileService,
    commands: CommandManager,
    terminals: TerminalManager,
    tunnels: TunnelManager,
    update_config: Option<UpdateConfig>,
}

impl CompanionCore {
    pub fn new(channel_epoch: u64, update_config: Option<UpdateConfig>) -> Self {
        let mut channel_epochs = HashMap::new();
        channel_epochs.insert(DVC_CHANNEL_CONTROL, channel_epoch);
        channel_epochs.insert(DVC_CHANNEL_MAINTENANCE, channel_epoch);
        channel_epochs.insert(DVC_CHANNEL_TUNNEL, channel_epoch);
        Self {
            default_epoch: channel_epoch,
            channel_epochs,
            idempotency: IdempotencyLedger::default(),
            files: FileService::default(),
            commands: CommandManager::default(),
            terminals: TerminalManager::default(),
            tunnels: TunnelManager::default(),
            update_config,
        }
    }

    pub fn set_channel_epoch(&mut self, epoch: u64) {
        self.default_epoch = epoch;
        for slot in self.channel_epochs.values_mut() {
            *slot = epoch;
        }
        self.tunnels.close_all_for_old_epoch(epoch);
    }

    /// Updates the epoch of a single independent DVC channel without disturbing the others.
    pub fn set_channel_epoch_for(&mut self, channel: &'static str, epoch: u64) {
        self.channel_epochs.insert(channel, epoch);
        if channel == DVC_CHANNEL_TUNNEL {
            self.tunnels.close_all_for_old_epoch(epoch);
        }
    }

    pub fn channel_epoch_for(&self, channel: &str) -> u64 {
        self.channel_epochs
            .get(channel)
            .copied()
            .unwrap_or(self.default_epoch)
    }

    pub fn is_busy(&self) -> bool {
        self.commands.active_count() > 0
            || self.terminals.active_count() > 0
            || self.tunnels.active_count() > 0
    }

    /// Handles a DVC request using the default/shared epoch (for unit tests).
    pub fn handle(&mut self, req: DvcRequest) -> DvcResponse {
        let channel = default_channel_for_op(&req.op);
        self.handle_on(channel, req)
    }

    /// Handles a DVC request fenced against `channel`'s own independent epoch.
    pub fn handle_on(&mut self, channel: &str, req: DvcRequest) -> DvcResponse {
        let current_epoch = self.channel_epoch_for(channel);
        if req.channel_epoch != current_epoch {
            return DvcResponse {
                version: DVC_PROTOCOL_VERSION,
                channel_epoch: current_epoch,
                request_id: req.request_id,
                payload: DvcPayload::Error {
                    code: DvcErrorCode::StaleEpoch,
                    message: format!(
                        "stale channel epoch {} on {channel}; current is {current_epoch}",
                        req.channel_epoch
                    ),
                },
            };
        }
        if let Err((code, message)) = validate_request(&req) {
            return DvcResponse {
                version: DVC_PROTOCOL_VERSION,
                channel_epoch: current_epoch,
                request_id: req.request_id,
                payload: DvcPayload::Error {
                    code,
                    message: message.to_owned(),
                },
            };
        }

        // Enforce caller- and requestId-bound idempotency on non-idempotent mutations.
        let mut record_fp = None;
        if is_idempotent_mutation(&req.op) {
            match self
                .idempotency
                .check(&req.caller, &req.request_id, &req.op)
            {
                IdempotencyLookup::Replay(payload) => {
                    return DvcResponse {
                        version: DVC_PROTOCOL_VERSION,
                        channel_epoch: current_epoch,
                        request_id: req.request_id,
                        payload,
                    };
                }
                IdempotencyLookup::Conflict => {
                    return DvcResponse {
                        version: DVC_PROTOCOL_VERSION,
                        channel_epoch: current_epoch,
                        request_id: req.request_id,
                        payload: conflict_payload(),
                    };
                }
                IdempotencyLookup::New(fp) => record_fp = Some(fp),
            }
        }

        let payload = self.dispatch_op(&req.op, &req.caller, current_epoch);
        if let Some(fp) = record_fp {
            self.idempotency
                .record(&req.caller, &req.request_id, fp, payload.clone());
        }

        DvcResponse {
            version: DVC_PROTOCOL_VERSION,
            channel_epoch: current_epoch,
            request_id: req.request_id,
            payload,
        }
    }

    fn dispatch_op(&mut self, op: &DvcOp, caller: &str, current_epoch: u64) -> DvcPayload {
        match op {
            DvcOp::Ping => DvcPayload::Ok {
                result: json!({
                    "version": COMPANION_VERSION,
                    "protocolVersion": DVC_PROTOCOL_VERSION,
                    "os": std::env::consts::OS,
                    "arch": std::env::consts::ARCH,
                }),
            },
            DvcOp::GuestInfo => {
                #[cfg(windows)]
                {
                    DvcPayload::Ok {
                        result: win32::probe_guest_info(COMPANION_VERSION),
                    }
                }
                #[cfg(not(windows))]
                {
                    DvcPayload::Ok {
                        result: json!({
                            "os": std::env::consts::OS,
                            "arch": std::env::consts::ARCH,
                            "companionVersion": COMPANION_VERSION,
                            "elevation": serde_json::Value::Null,
                            "prtStatus": serde_json::Value::Null,
                        }),
                    }
                }
            }
            DvcOp::UpdateStatus => DvcPayload::Ok {
                result: json!({
                    "version": COMPANION_VERSION,
                    "busy": self.is_busy(),
                    "activeCommands": self.commands.active_count(),
                    "activeTerminals": self.terminals.active_count(),
                    "activeTunnels": self.tunnels.active_count(),
                    "releaseDriveConfigured": self.update_config.is_some(),
                    "releaseArtifactPresent": self
                        .update_config
                        .as_ref()
                        .is_some_and(|cfg| cfg.release_artifact.is_file()),
                }),
            },
            DvcOp::UpdateActivate {
                expected_sha256,
                expected_bytes,
            } => match &self.update_config {
                Some(cfg) => {
                    activate_update(cfg, expected_sha256, *expected_bytes, self.is_busy(), false)
                }
                None => DvcPayload::Error {
                    code: DvcErrorCode::NotFound,
                    message: "release drive is not configured".to_owned(),
                },
            },
            DvcOp::CommandRun {
                executable,
                args,
                cwd,
                env,
                elevation,
                wait_ms,
                timeout_ms,
            } => self.commands.run(CommandSpec {
                executable,
                args,
                cwd: cwd.as_deref(),
                env,
                elevation: *elevation,
                wait_ms: *wait_ms,
                timeout_ms: *timeout_ms,
            }),
            DvcOp::CommandRead { run_id, cursor } => self.commands.read(run_id, *cursor),
            DvcOp::CommandStdin { run_id, data, eof } => self.commands.stdin(run_id, data, *eof),
            DvcOp::CommandCancel { run_id } => self.commands.cancel(run_id),
            DvcOp::TerminalCreate { cols, rows, cwd } => {
                self.terminals.create(*cols, *rows, cwd.clone())
            }
            DvcOp::TerminalList => self.terminals.list(),
            DvcOp::TerminalRead {
                terminal_id,
                cursor,
            } => self.terminals.read(terminal_id, *cursor),
            DvcOp::TerminalControl {
                terminal_id,
                holder,
            } => self.terminals.control(terminal_id, *holder, caller),
            DvcOp::TerminalInput {
                terminal_id,
                epoch,
                data,
            } => self.terminals.input(terminal_id, *epoch, data, caller),
            DvcOp::TerminalResize {
                terminal_id,
                epoch,
                cols,
                rows,
            } => self
                .terminals
                .resize(terminal_id, *epoch, *cols, *rows, caller),
            DvcOp::TerminalClose { terminal_id, epoch } => {
                self.terminals.close(terminal_id, *epoch, caller)
            }
            DvcOp::FileRead {
                path,
                offset,
                max_bytes,
                encoding,
            } => self.files.file_read(path, *offset, *max_bytes, *encoding),
            DvcOp::FileList { path, limit } => self.files.file_list(path, *limit),
            DvcOp::FileWrite {
                path,
                offset,
                data_base64,
                total_size,
                expected_sha256,
                overwrite,
            } => self.files.file_write(
                path,
                *offset,
                data_base64,
                *total_size,
                expected_sha256,
                *overwrite,
            ),
            DvcOp::TunnelOpen {
                stream_id,
                guest_port,
            } => self.tunnels.open(*stream_id, *guest_port, current_epoch),
            DvcOp::TunnelData {
                stream_id,
                data_base64,
            } => self.tunnels.exchange(*stream_id, data_base64),
            DvcOp::TunnelClose { stream_id } => self.tunnels.close(*stream_id),
            DvcOp::WindowList {
                title_contains,
                process_name,
                wait_ms,
            } => {
                #[cfg(windows)]
                {
                    win32::window_list(title_contains.as_deref(), process_name.as_deref(), *wait_ms)
                }
                #[cfg(not(windows))]
                {
                    let _ = (title_contains, process_name, wait_ms);
                    DvcPayload::Error {
                        code: DvcErrorCode::Unsupported,
                        message: "window_list requires Windows guest backend".to_owned(),
                    }
                }
            }
            DvcOp::WindowActivate { window_ref } => {
                #[cfg(windows)]
                {
                    win32::window_activate(window_ref)
                }
                #[cfg(not(windows))]
                {
                    let _ = window_ref;
                    DvcPayload::Error {
                        code: DvcErrorCode::Unsupported,
                        message: "window_activate requires Windows guest backend".to_owned(),
                    }
                }
            }
            DvcOp::WindowState {
                window_ref,
                query,
                interactive_only,
                compact,
            } => {
                #[cfg(windows)]
                {
                    win32::window_state(
                        window_ref.as_deref(),
                        query.as_deref(),
                        *interactive_only,
                        *compact,
                    )
                }
                #[cfg(not(windows))]
                {
                    let _ = (window_ref, query, interactive_only, compact);
                    DvcPayload::Error {
                        code: DvcErrorCode::Unsupported,
                        message: "window_state requires Windows guest backend".to_owned(),
                    }
                }
            }
        }
    }
}

fn default_channel_for_op(op: &DvcOp) -> &'static str {
    match op {
        DvcOp::Ping | DvcOp::GuestInfo | DvcOp::UpdateStatus | DvcOp::UpdateActivate { .. } => {
            DVC_CHANNEL_MAINTENANCE
        }
        DvcOp::TunnelOpen { .. } | DvcOp::TunnelData { .. } | DvcOp::TunnelClose { .. } => {
            DVC_CHANNEL_TUNNEL
        }
        _ => DVC_CHANNEL_CONTROL,
    }
}

fn is_idempotent_mutation(op: &DvcOp) -> bool {
    matches!(
        op,
        DvcOp::CommandRun { .. }
            | DvcOp::CommandStdin { .. }
            | DvcOp::TerminalCreate { .. }
            | DvcOp::UpdateActivate { .. }
    )
}
