use serde::{Deserialize, Serialize};
use ts_rs::TS;

pub mod dvc;
pub mod frame;
pub mod ipc;
mod target;
pub mod trajectory;
pub use target::{CanonicalTarget, TargetError, TargetProvider};
pub use trajectory::{
    ClickPoint, PayloadStatus, RecordingDetail, TrajectoryCapture, TrajectoryEvent,
    TrajectoryMetadata, TrajectoryPayload,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ConnectionPrefs {
    pub width: u32,
    pub height: u32,
    pub clipboard: bool,
    pub reduced_effects: bool,
}

impl Default for ConnectionPrefs {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 720,
            clipboard: true,
            reduced_effects: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Opening,
    Connected,
    Reconnecting,
    Interrupted,
    Closed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct SessionSummary {
    pub target_id: CanonicalTarget,
    pub provider: TargetProvider,
    pub user: String,
    pub state: SessionState,
    #[ts(type = "number")]
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    pub auth_status: String,
    pub companion_status: String,
    /// A person has taken over: the agent's mouse, keyboard, clipboard, and window
    /// actions are turned away.
    pub human_takeover: bool,
    pub recording: RecordingDetail,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub disconnect_reason: Option<String>,
}

/// A rectangle in full-desktop physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DesktopObserveRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub region: Option<Rect>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub since: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub settle_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct DesktopObserveResponse {
    pub observation_id: String,
    #[ts(type = "number")]
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    pub unchanged: bool,
    pub baseline_reset: bool,
    pub human_takeover: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub crop: Option<Rect>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub png_base64: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum InputPath {
    RdpClient,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum MouseButton {
    #[default]
    Left,
    Middle,
    Right,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub enum InputAction {
    Click {
        x: u32,
        y: u32,
        #[serde(default)]
        button: MouseButton,
    },
    DoubleClick {
        x: u32,
        y: u32,
        #[serde(default)]
        button: MouseButton,
    },
    #[serde(rename_all = "camelCase")]
    Drag {
        from_x: u32,
        from_y: u32,
        to_x: u32,
        to_y: u32,
        #[serde(default)]
        button: MouseButton,
    },
    #[serde(rename_all = "camelCase")]
    Scroll {
        x: u32,
        y: u32,
        #[serde(default)]
        delta_x: i32,
        delta_y: i32,
    },
    Key {
        key: String,
    },
    Type {
        text: String,
    },
    /// Types the secret of this name from the operator's credentials file.
    TypeSecret {
        name: String,
    },
    Wait {
        #[ts(type = "number")]
        ms: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DesktopInputRequest {
    pub observation_id: String,
    #[ts(type = "number")]
    pub generation: u64,
    pub actions: Vec<InputAction>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ActionStatus {
    Done,
    Failed,
    NotAttempted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ActionResult {
    #[ts(type = "number")]
    pub index: usize,
    pub status: ActionStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum BatchOutcome {
    Completed,
    Stopped,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct DesktopInputResponse {
    pub outcome: BatchOutcome,
    pub input_path: InputPath,
    pub results: Vec<ActionResult>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ClipboardReadResponse {
    pub text: String,
    /// True when the text came from the worker's cache rather than a fresh guest fetch.
    pub cached: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ClipboardWriteRequest {
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ClipboardWriteResponse {
    /// True when the text format list was announced to the guest (nothing is pasted).
    pub announced: bool,
    #[ts(type = "number")]
    pub bytes: usize,
}
