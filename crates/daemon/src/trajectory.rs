use std::{
    fs::{File, OpenOptions, create_dir_all},
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

use rdp_use_protocol::{RetentionPolicy, TrajectoryCapture, TrajectoryEvent, TrajectoryMetadata};
use tokio::sync::broadcast;
use uuid::Uuid;

/// A new event log for one session generation. The writer never opens an existing file.
pub struct TrajectoryStore {
    file: File,
    path: PathBuf,
    next_seq: u64,
    policy: RetentionPolicy,
    events: broadcast::Sender<Arc<TrajectoryEvent>>,
}

impl TrajectoryStore {
    pub(crate) fn with_broadcast(
        directory: Option<&Path>,
        events: broadcast::Sender<Arc<TrajectoryEvent>>,
    ) -> io::Result<Self> {
        let name = format!("rdp-use-{}.jsonl", Uuid::new_v4());
        let path = if let Some(directory) = directory {
            create_dir_all(directory)?;
            directory.join(name)
        } else {
            std::env::temp_dir().join(name)
        };
        let mut options = OpenOptions::new();
        options.append(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&path)?;
        Ok(Self {
            file,
            path,
            next_seq: 1,
            policy: RetentionPolicy::default(),
            events,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn set_retention_policy(&mut self, policy: RetentionPolicy) {
        self.policy = policy;
    }

    pub fn retention_policy(&self) -> RetentionPolicy {
        self.policy
    }

    pub fn append(
        &mut self,
        mut metadata: TrajectoryMetadata,
        capture: TrajectoryCapture,
    ) -> io::Result<()> {
        metadata.seq = self.next_seq;
        let event = Arc::new(TrajectoryEvent::new(metadata, self.policy, capture));
        let mut line = serde_json::to_vec(event.as_ref())?;
        line.push(b'\n');
        self.file.write_all(&line)?;
        self.next_seq += 1;
        let _ = self.events.send(event);
        Ok(())
    }

    pub fn events(&self) -> io::Result<Vec<TrajectoryEvent>> {
        read_events(&self.path)
    }
}

pub(crate) fn read_events(path: &Path) -> io::Result<Vec<TrajectoryEvent>> {
    let reader = BufReader::new(File::open(path)?);
    reader
        .lines()
        .map(|line| Ok(serde_json::from_str(&line?)?))
        .collect()
}
