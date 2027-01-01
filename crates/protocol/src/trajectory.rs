use std::str::FromStr;

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::{CanonicalTarget, InputAction, InputPath, Rect};

/// How much a recording keeps. No setting keeps sign-in credentials or tokens.
///
/// Metadata is the default: a full recording also holds what was on the screen or typed,
/// even a password, and nobody should get that without having chosen it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum RecordingDetail {
    #[default]
    Metadata,
    Full,
}

impl FromStr for RecordingDetail {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "metadata" => Ok(Self::Metadata),
            "full" => Ok(Self::Full),
            _ => Err("recording detail must be 'metadata' or 'full'"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum PayloadStatus {
    MetadataOnly,
    Retained,
    Withheld,
    Unchanged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ClickPoint {
    pub x: u32,
    pub y: u32,
    pub path: InputPath,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub blocked: Option<bool>,
}

/// Metadata fields must describe the operation without including raw payloads.
/// In particular, use a fixed description or counts for `summary`, not action text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct TrajectoryMetadata {
    #[ts(type = "number")]
    pub seq: u64,
    #[ts(type = "number")]
    pub timestamp_ms: u64,
    pub op: String,
    pub caller: String,
    pub target_id: CanonicalTarget,
    #[ts(type = "number")]
    pub generation: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub request_id: Option<String>,
    #[ts(type = "number")]
    pub duration_ms: u64,
    pub outcome: String,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub click: Option<ClickPoint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub crop: Option<Rect>,
}

/// Sensitive content; it becomes part of an event only in a full recording.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct TrajectoryPayload {
    /// Full-desktop screenshot at this step, as `<recordingId>/<frame>`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub frame_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[ts(as = "Option<Vec<InputAction>>", optional)]
    pub actions: Vec<InputAction>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub clipboard_text: Option<String>,
    /// Companion operation, without file contents or environment values.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "unknown")]
    pub request: Option<serde_json::Value>,
    /// The companion's answer, without file contents.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "unknown")]
    pub response: Option<serde_json::Value>,
}

pub enum TrajectoryCapture {
    None,
    Withheld,
    Unchanged { frame_ref: Option<String> },
    Available(TrajectoryPayload),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "payloadStatus", rename_all = "snake_case")]
enum EventContent {
    MetadataOnly,
    Retained {
        #[serde(flatten)]
        payload: TrajectoryPayload,
    },
    Withheld,
    Unchanged {
        #[serde(rename = "frameRef", skip_serializing_if = "Option::is_none")]
        #[ts(rename = "frameRef", optional)]
        frame_ref: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct TrajectoryEvent {
    #[serde(flatten)]
    pub metadata: TrajectoryMetadata,
    #[serde(flatten)]
    content: EventContent,
}

impl TrajectoryEvent {
    pub fn new(
        metadata: TrajectoryMetadata,
        detail: RecordingDetail,
        capture: TrajectoryCapture,
    ) -> Self {
        let content = match capture {
            TrajectoryCapture::None => EventContent::MetadataOnly,
            TrajectoryCapture::Available(payload) if detail == RecordingDetail::Full => {
                EventContent::Retained { payload }
            }
            TrajectoryCapture::Available(_) | TrajectoryCapture::Withheld => EventContent::Withheld,
            TrajectoryCapture::Unchanged { frame_ref } => EventContent::Unchanged {
                frame_ref: match detail {
                    RecordingDetail::Metadata => None,
                    RecordingDetail::Full => frame_ref,
                },
            },
        };
        Self { metadata, content }
    }

    pub fn payload_status(&self) -> PayloadStatus {
        match self.content {
            EventContent::MetadataOnly => PayloadStatus::MetadataOnly,
            EventContent::Retained { .. } => PayloadStatus::Retained,
            EventContent::Withheld => PayloadStatus::Withheld,
            EventContent::Unchanged { .. } => PayloadStatus::Unchanged,
        }
    }
}
