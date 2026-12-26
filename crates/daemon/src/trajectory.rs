//! Recordings on disk. Each session generation gets one directory:
//!
//! ```text
//! <recording dir>/<recordingId>/recording.json   what was recorded, and in how much detail
//!                               events.jsonl     one event per line, append-only
//!                               frames/          screenshots, kept only by a full recording
//! ```

use std::{
    fmt::Write as _,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use rdp_use_protocol::{
    CanonicalTarget, RecordingDetail, TrajectoryCapture, TrajectoryEvent, TrajectoryMetadata,
    frame::encode_png,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::observe::Frame;

const INFO_FILE: &str = "recording.json";
const EVENTS_FILE: &str = "events.jsonl";
const FRAMES_DIR: &str = "frames";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordingInfo {
    pub recording_id: String,
    pub target_id: CanonicalTarget,
    pub user: String,
    pub generation: u64,
    pub started_at_ms: u64,
    pub detail: RecordingDetail,
}

/// Writes the recording of one session generation. It never opens an existing recording.
pub struct TrajectoryStore {
    file: File,
    directory: PathBuf,
    recording_id: String,
    next_seq: u64,
    detail: RecordingDetail,
    events: broadcast::Sender<Arc<TrajectoryEvent>>,
}

impl TrajectoryStore {
    pub(crate) fn create(
        root: &Path,
        target_id: &CanonicalTarget,
        user: &str,
        generation: u64,
        detail: RecordingDetail,
        events: broadcast::Sender<Arc<TrajectoryEvent>>,
    ) -> io::Result<Self> {
        let started_at_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
        let recording_id = format!("{started_at_ms}-{}", Uuid::new_v4().simple());
        let directory = root.join(&recording_id);
        create_private_dir(&directory)?;
        if detail == RecordingDetail::Full {
            create_private_dir(&directory.join(FRAMES_DIR))?;
        }
        let file = create_private_file(&directory.join(EVENTS_FILE))?;
        // Written last: a recording is listed only once it can be read.
        let info = serde_json::to_vec(&RecordingInfo {
            recording_id: recording_id.clone(),
            target_id: target_id.clone(),
            user: user.to_owned(),
            generation,
            started_at_ms,
            detail,
        })?;
        create_private_file(&directory.join(INFO_FILE))?.write_all(&info)?;
        Ok(Self {
            file,
            directory,
            recording_id,
            next_seq: 1,
            detail,
            events,
        })
    }

    pub fn path(&self) -> PathBuf {
        self.directory.join(EVENTS_FILE)
    }

    pub fn is_full(&self) -> bool {
        self.detail == RecordingDetail::Full
    }

    pub fn append(
        &mut self,
        mut metadata: TrajectoryMetadata,
        capture: TrajectoryCapture,
    ) -> io::Result<()> {
        metadata.seq = self.next_seq;
        let event = Arc::new(TrajectoryEvent::new(metadata, self.detail, capture));
        let mut line = serde_json::to_vec(event.as_ref())?;
        line.push(b'\n');
        self.file.write_all(&line)?;
        self.next_seq += 1;
        let _ = self.events.send(event);
        Ok(())
    }

    /// Stores a screenshot and returns its `frameRef`. Identical frames share one file.
    pub fn store_frame(&self, frame: &Frame) -> io::Result<String> {
        let digest = Sha256::new()
            .chain_update(frame.width.to_le_bytes())
            .chain_update(frame.height.to_le_bytes())
            .chain_update(frame.pixels())
            .finalize();
        let mut name = String::with_capacity(64);
        for byte in digest {
            let _ = write!(name, "{byte:02x}");
        }
        let path = frame_path(&self.directory, &name);
        if !path.exists() {
            let png =
                encode_png(frame.pixels(), frame.width, frame.height).map_err(io::Error::other)?;
            let partial = path.with_extension("tmp");
            let _ = fs::remove_file(&partial);
            create_private_file(&partial)?.write_all(&png)?;
            fs::rename(partial, path)?;
        }
        Ok(format!("{}/{name}", self.recording_id))
    }

    pub fn events(&self) -> io::Result<Vec<TrajectoryEvent>> {
        read_events(&self.path())
    }
}

/// Every readable recording under `root`, newest first.
pub(crate) fn list(root: &Path) -> io::Result<Vec<RecordingInfo>> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut recordings = Vec::new();
    for entry in entries {
        if let Some(id) = entry?.file_name().to_str()
            && let Some(info) = info(root, id)?
        {
            recordings.push(info);
        }
    }
    recordings.sort_unstable_by(|left, right| {
        (right.started_at_ms, &right.recording_id).cmp(&(left.started_at_ms, &left.recording_id))
    });
    Ok(recordings)
}

/// `None` when `id` names no recording, or one whose creation never finished.
pub(crate) fn info(root: &Path, id: &str) -> io::Result<Option<RecordingInfo>> {
    if !is_plain_name(id) {
        return Ok(None);
    }
    match fs::read(root.join(id).join(INFO_FILE)) {
        Ok(raw) => Ok(serde_json::from_slice(&raw).ok()),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

pub(crate) fn recording_events(root: &Path, id: &str) -> io::Result<Vec<TrajectoryEvent>> {
    read_events(&root.join(id).join(EVENTS_FILE))
}

/// The PNG behind a `frameRef`, given as its two parts.
pub(crate) fn frame(root: &Path, id: &str, name: &str) -> io::Result<Option<Vec<u8>>> {
    if !is_plain_name(id) || !is_plain_name(name) {
        return Ok(None);
    }
    match fs::read(frame_path(&root.join(id), name)) {
        Ok(png) => Ok(Some(png)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(crate) fn read_events(path: &Path) -> io::Result<Vec<TrajectoryEvent>> {
    fs::read_to_string(path)?
        .split_inclusive('\n')
        // A crash can leave the last line unfinished.
        .filter(|line| line.ends_with('\n'))
        .map(|line| Ok(serde_json::from_str(line)?))
        .collect()
}

fn frame_path(directory: &Path, name: &str) -> PathBuf {
    directory.join(FRAMES_DIR).join(format!("{name}.png"))
}

/// IDs come from callers, so nothing that could leave the recording directory passes.
fn is_plain_name(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

fn create_private_dir(path: &Path) -> io::Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

fn create_private_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.append(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}
