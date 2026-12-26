//! Retained explicit-executable commands (no implicit shell) with bounded waits,
//! resumable stdout/stderr cursors, bounded stdin delivery, and best-effort cancellation.
//!
//! Command arguments, stdin, and output are never logged; they exist only in the
//! retained run and the direct responses to its caller.

use std::{
    collections::{BTreeMap, VecDeque},
    io::{self, ErrorKind, Read, Write},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    thread,
    time::{Duration, Instant},
};

use rdp_use_protocol::dvc::{DvcErrorCode, DvcPayload, ElevationMode};
use serde_json::json;
use uuid::Uuid;

/// Retained runs; the oldest finished run whose output drained is evicted when full.
pub const MAX_RETAINED_COMMANDS: usize = 32;
/// Combined stdout/stderr bytes retained per run; older output is dropped and reported as a gap.
pub const MAX_RETAINED_OUTPUT_BYTES: usize = 512 * 1024;
/// Applied when `waitMs` is omitted (0).
pub const DEFAULT_WAIT_MS: u32 = 5_000;
/// Kept below the 15 s DVC call timeout so a bounded wait never looks like lost delivery.
pub const MAX_WAIT_MS: u32 = 12_000;
/// Applied when `timeoutMs` is omitted (0).
pub const DEFAULT_TIMEOUT_MS: u32 = 60_000;
pub const MAX_TIMEOUT_MS: u32 = 600_000;
/// Stdin bytes accepted but not yet written to the child; further writes are refused as busy.
pub const MAX_STDIN_QUEUE_BYTES: usize = 256 * 1024;

/// Bounds `command_cancel`, including the termination request itself.
const CANCEL_OBSERVE: Duration = Duration::from_millis(500);
/// Bounds the watcher's termination request after the run timeout elapses.
const TIMEOUT_TERMINATE: Duration = Duration::from_secs(5);
const EXIT_POLL: Duration = Duration::from_millis(20);
const READ_CHUNK: usize = 8 * 1024;

pub struct CommandSpec<'a> {
    pub executable: &'a str,
    pub args: &'a [String],
    pub cwd: Option<&'a str>,
    pub env: &'a BTreeMap<String, String>,
    pub elevation: ElevationMode,
    pub wait_ms: u32,
    pub timeout_ms: u32,
}

#[derive(Default)]
pub struct CommandManager {
    /// Insertion-ordered so eviction removes the oldest finished run.
    runs: Vec<RetainedCommand>,
}

struct RetainedCommand {
    run_id: String,
    elevation: ElevationMode,
    shared: Arc<Shared>,
}

impl Drop for RetainedCommand {
    /// Lets the stdin writer close the pipe and exit instead of waiting for input forever.
    fn drop(&mut self) {
        lock(&self.shared.stdin).closed = true;
        self.shared.stdin_ready.notify_one();
    }
}

struct Shared {
    state: Mutex<RunState>,
    changed: Condvar,
    child: Mutex<Child>,
    stdin: Mutex<StdinQueue>,
    stdin_ready: Condvar,
}

struct RunState {
    output: OutputRing,
    open_readers: u8,
    /// Set only once the process exit was actually observed.
    exited: bool,
    exit_code: Option<i32>,
    timed_out: bool,
    cleanup: Cleanup,
    /// The process could no longer be observed; whether it still runs is unknown.
    observation_error: Option<String>,
    /// A pipe read failed, so the retained output may be incomplete.
    output_error: Option<String>,
}

impl RunState {
    fn running(&self) -> bool {
        !self.exited && self.observation_error.is_none()
    }

    fn output_complete(&self) -> bool {
        self.open_readers == 0 && self.output_error.is_none()
    }
}

/// Stdin writes awaiting delivery by the writer thread.
#[derive(Default)]
struct StdinQueue {
    items: VecDeque<Vec<u8>>,
    /// Accepted bytes not yet written to the child, including the write in flight.
    queued_bytes: usize,
    /// EOF was requested; the writer closes the pipe once `items` drain.
    closed: bool,
    /// Writing to the child's stdin failed; later writes are rejected.
    broken: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Cleanup {
    /// No termination was requested.
    None,
    /// Termination was requested; exit not yet observed.
    Pending,
    /// Exit was observed after termination was requested.
    Observed,
    /// Termination request failed or the process can no longer be observed.
    Unknown,
}

impl Cleanup {
    fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Pending => "pending",
            Self::Observed => "observed",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stream {
    Stdout,
    Stderr,
}

impl Stream {
    fn as_str(self) -> &'static str {
        match self {
            Self::Stdout => "stdout",
            Self::Stderr => "stderr",
        }
    }
}

/// Ordered output chunks addressed by a monotonic byte cursor across both streams.
/// Every chunk holds whole UTF-8 code points, so chunk-boundary cursors never split one.
#[derive(Default)]
struct OutputRing {
    chunks: VecDeque<(Stream, Vec<u8>)>,
    base: u64,
    end: u64,
}

impl OutputRing {
    fn push(&mut self, stream: Stream, data: &[u8]) {
        self.chunks.push_back((stream, data.to_vec()));
        self.end += data.len() as u64;
        while self.end - self.base > MAX_RETAINED_OUTPUT_BYTES as u64 {
            let Some((_, dropped)) = self.chunks.pop_front() else {
                break;
            };
            self.base += dropped.len() as u64;
        }
    }

    /// Returns `(gap, stdout, stderr)` for retained output at or after `cursor`.
    fn read_from(&self, cursor: u64) -> (bool, String, String) {
        let start = cursor.max(self.base);
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let mut offset = self.base;
        for (stream, data) in &self.chunks {
            let chunk_end = offset + data.len() as u64;
            if chunk_end > start {
                let skip = start.saturating_sub(offset) as usize;
                let target = match stream {
                    Stream::Stdout => &mut stdout,
                    Stream::Stderr => &mut stderr,
                };
                target.extend_from_slice(&data[skip..]);
            }
            offset = chunk_end;
        }
        (
            cursor < self.base,
            String::from_utf8_lossy(&stdout).into_owned(),
            String::from_utf8_lossy(&stderr).into_owned(),
        )
    }
}

impl CommandManager {
    /// Runs whose exit was not observed, including ones that can no longer be observed.
    pub fn active_count(&self) -> usize {
        self.runs
            .iter()
            .filter(|run| !lock(&run.shared.state).exited)
            .count()
    }

    pub fn run(&mut self, spec: CommandSpec<'_>) -> DvcPayload {
        if let Err(denied) = authorize(spec.elevation) {
            return denied;
        }
        if self.runs.len() >= MAX_RETAINED_COMMANDS {
            let finished = self.runs.iter().position(|run| {
                let state = lock(&run.shared.state);
                state.exited && state.open_readers == 0
            });
            match finished {
                Some(index) => {
                    self.runs.remove(index);
                }
                None => {
                    return err(
                        DvcErrorCode::Busy,
                        format!(
                            "{MAX_RETAINED_COMMANDS} retained commands are still running or draining output"
                        ),
                    );
                }
            }
        }

        // Never invokes a shell unless the caller explicitly names one as `executable`.
        let mut cmd = Command::new(spec.executable);
        cmd.args(spec.args)
            .envs(spec.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(dir) = spec.cwd {
            cmd.current_dir(dir);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(crate::win32::CREATE_NO_WINDOW);
        }
        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(e) => {
                return err(
                    DvcErrorCode::IoError,
                    format!("failed to start {}: {e}", spec.executable),
                );
            }
        };
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            unreachable!("all stdio handles were configured as piped");
        };

        let shared = Arc::new(Shared {
            state: Mutex::new(RunState {
                output: OutputRing::default(),
                open_readers: 2,
                exited: false,
                exit_code: None,
                timed_out: false,
                cleanup: Cleanup::None,
                observation_error: None,
                output_error: None,
            }),
            changed: Condvar::new(),
            child: Mutex::new(child),
            stdin: Mutex::default(),
            stdin_ready: Condvar::new(),
        });
        let stdin_shared = Arc::clone(&shared);
        thread::spawn(move || feed_stdin(&stdin_shared, stdin));
        let pump_shared = Arc::clone(&shared);
        thread::spawn(move || pump_output(&pump_shared, Stream::Stdout, stdout));
        let pump_shared = Arc::clone(&shared);
        thread::spawn(move || pump_output(&pump_shared, Stream::Stderr, stderr));
        let timeout = bounded_ms(spec.timeout_ms, DEFAULT_TIMEOUT_MS, MAX_TIMEOUT_MS);
        let watch_shared = Arc::clone(&shared);
        thread::spawn(move || watch_exit(&watch_shared, timeout));

        let run = RetainedCommand {
            run_id: format!("run-{}", Uuid::new_v4()),
            elevation: spec.elevation,
            shared,
        };
        settle(
            &run.shared,
            bounded_ms(spec.wait_ms, DEFAULT_WAIT_MS, MAX_WAIT_MS),
        );
        let payload = snapshot(&run, 0);
        self.runs.push(run);
        payload
    }

    pub fn read(&self, run_id: &str, cursor: u64) -> DvcPayload {
        let Some(run) = self.find(run_id) else {
            return not_found(run_id);
        };
        snapshot(run, cursor)
    }

    pub fn stdin(&self, run_id: &str, data: &str, eof: bool) -> DvcPayload {
        let Some(run) = self.find(run_id) else {
            return not_found(run_id);
        };
        if lock(&run.shared.state).exited {
            return err(DvcErrorCode::Conflict, "command has already exited");
        }
        let mut queue = lock(&run.shared.stdin);
        if queue.closed || queue.broken {
            return err(DvcErrorCode::Conflict, "command stdin is already closed");
        }
        if queue.queued_bytes + data.len() > MAX_STDIN_QUEUE_BYTES {
            return err(
                DvcErrorCode::Busy,
                "command stdin queue is full; wait for process to consume input",
            );
        }
        if !data.is_empty() {
            queue.items.push_back(data.as_bytes().to_vec());
            queue.queued_bytes += data.len();
        }
        queue.closed = eof;
        drop(queue);
        run.shared.stdin_ready.notify_one();
        DvcPayload::Ok {
            result: json!({
                "runId": run.run_id,
                "bytesAccepted": data.len(),
                "eof": eof,
            }),
        }
    }

    pub fn cancel(&self, run_id: &str) -> DvcPayload {
        let Some(run) = self.find(run_id) else {
            return not_found(run_id);
        };
        // The deadline also bounds the termination request, so cancel never outlives it.
        let deadline = Instant::now() + CANCEL_OBSERVE;
        if !lock(&run.shared.state).exited {
            request_termination(&run.shared, deadline);
            let mut state = lock(&run.shared.state);
            while !state.exited && state.observation_error.is_none() {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                state = run
                    .shared
                    .changed
                    .wait_timeout(state, deadline - now)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            }
        }
        let state = lock(&run.shared.state);
        let cleanup = if state.exited {
            Cleanup::Observed
        } else {
            state.cleanup
        };
        DvcPayload::Ok {
            result: json!({
                "runId": run.run_id,
                "running": state.running(),
                "exitCode": state.exit_code,
                "cleanup": cleanup.as_str(),
                "observationError": state.observation_error,
            }),
        }
    }

    fn find(&self, run_id: &str) -> Option<&RetainedCommand> {
        self.runs.iter().find(|run| run.run_id == run_id)
    }
}

#[cfg(windows)]
fn authorize(elevation: ElevationMode) -> Result<(), DvcPayload> {
    match (elevation, crate::win32::probe_elevation()) {
        (ElevationMode::Limited, Some("standard"))
        | (ElevationMode::Elevated, Some("elevated")) => Ok(()),
        (ElevationMode::Limited, Some(_)) => Err(err(
            DvcErrorCode::AuthorityDenied,
            "limited execution requires the signed-in user's limited token, which is unavailable to this elevated companion; refusing to escalate",
        )),
        (ElevationMode::Elevated, Some(_)) => Err(err(
            DvcErrorCode::AuthorityDenied,
            "companion is running with a standard token; elevated execution requires an elevated companion",
        )),
        (_, None) => Err(err(
            DvcErrorCode::AuthorityDenied,
            "companion token elevation could not be determined; refusing to run",
        )),
    }
}

/// Non-Windows backends have no Windows token split; the requested mode is only recorded.
#[cfg(not(windows))]
fn authorize(_elevation: ElevationMode) -> Result<(), DvcPayload> {
    Ok(())
}

fn feed_stdin(shared: &Shared, mut pipe: ChildStdin) {
    loop {
        let data = {
            let mut queue = lock(&shared.stdin);
            loop {
                if let Some(data) = queue.items.pop_front() {
                    break data;
                }
                if queue.closed {
                    // Dropping the pipe delivers EOF to the child.
                    return;
                }
                queue = shared
                    .stdin_ready
                    .wait(queue)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };
        let written = pipe.write_all(&data).and_then(|()| pipe.flush());
        let mut queue = lock(&shared.stdin);
        if written.is_err() {
            queue.broken = true;
            queue.items.clear();
            queue.queued_bytes = 0;
            return;
        }
        queue.queued_bytes -= data.len();
    }
}

/// Retains `pipe` output as whole UTF-8 code points, carrying a split trailing sequence into
/// the next read; only a sequence still incomplete when the stream ends becomes U+FFFD.
fn pump_output(shared: &Shared, stream: Stream, mut pipe: impl Read) {
    let mut buf = [0u8; READ_CHUNK];
    let mut carry = Vec::new();
    let mut text = String::with_capacity(READ_CHUNK);
    let failure = loop {
        let n = match pipe.read(&mut buf) {
            Ok(0) => break None,
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => break Some(e),
        };
        text.clear();
        if carry.is_empty() {
            let tail = decode_utf8(&buf[..n], &mut text);
            carry.extend_from_slice(&buf[n - tail..n]);
        } else {
            carry.extend_from_slice(&buf[..n]);
            let tail = decode_utf8(&carry, &mut text);
            carry.drain(..carry.len() - tail);
        }
        if !text.is_empty() {
            lock(&shared.state).output.push(stream, text.as_bytes());
            shared.changed.notify_all();
        }
    };
    let mut state = lock(&shared.state);
    if !carry.is_empty() {
        let mut replacement = [0u8; 3];
        let replacement = char::REPLACEMENT_CHARACTER.encode_utf8(&mut replacement);
        state.output.push(stream, replacement.as_bytes());
    }
    if let Some(e) = failure {
        state
            .output_error
            .get_or_insert_with(|| format!("{} read failed: {e}", stream.as_str()));
    }
    state.open_readers -= 1;
    drop(state);
    shared.changed.notify_all();
}

/// Appends the decodable prefix of `bytes` to `out`, replacing invalid sequences with U+FFFD,
/// and returns the length of a trailing incomplete sequence left undecoded.
fn decode_utf8(bytes: &[u8], out: &mut String) -> usize {
    let mut chunks = bytes.utf8_chunks().peekable();
    while let Some(chunk) = chunks.next() {
        out.push_str(chunk.valid());
        let invalid = chunk.invalid();
        if invalid.is_empty() {
            continue;
        }
        if chunks.peek().is_none()
            && std::str::from_utf8(invalid).is_err_and(|e| e.error_len().is_none())
        {
            return invalid.len();
        }
        out.push(char::REPLACEMENT_CHARACTER);
    }
    0
}

fn watch_exit(shared: &Shared, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    loop {
        let status = lock(&shared.child).try_wait();
        match status {
            Ok(Some(status)) => {
                let mut state = lock(&shared.state);
                state.exited = true;
                state.exit_code = status.code();
                if state.cleanup != Cleanup::None {
                    state.cleanup = Cleanup::Observed;
                }
                break;
            }
            Ok(None) => {}
            Err(e) => {
                // The process can no longer be observed; it is not reported as exited.
                let mut state = lock(&shared.state);
                state.observation_error = Some(e.to_string());
                state.cleanup = Cleanup::Unknown;
                break;
            }
        }
        if !timed_out && Instant::now() >= deadline {
            timed_out = true;
            lock(&shared.state).timed_out = true;
            request_termination(shared, Instant::now() + TIMEOUT_TERMINATE);
        }
        thread::sleep(EXIT_POLL);
    }
    shared.changed.notify_all();
}

/// Requests best-effort process-tree termination within `deadline` and records the cleanup state.
fn request_termination(shared: &Shared, deadline: Instant) {
    let result = terminate(shared, deadline);
    let mut state = lock(&shared.state);
    state.cleanup = match (state.exited, result) {
        (true, _) => Cleanup::Observed,
        (false, Ok(())) if state.observation_error.is_none() => Cleanup::Pending,
        (false, _) => Cleanup::Unknown,
    };
    drop(state);
    shared.changed.notify_all();
}

#[cfg(windows)]
fn terminate(shared: &Shared, deadline: Instant) -> io::Result<()> {
    // `Child` keeps the process handle open, so the PID cannot be reused once unlocked;
    // the child lock is never held across the external taskkill wait.
    let pid = lock(&shared.child).id();
    crate::win32::kill_process_tree(pid, deadline)
}

#[cfg(not(windows))]
fn terminate(shared: &Shared, _deadline: Instant) -> io::Result<()> {
    lock(&shared.child).kill()
}

/// Waits until the process exited (or became unobservable) and both output pipes drained,
/// or `wait` elapses.
fn settle(shared: &Shared, wait: Duration) {
    let deadline = Instant::now() + wait;
    let mut state = lock(&shared.state);
    while !((state.exited || state.observation_error.is_some()) && state.open_readers == 0) {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        state = shared
            .changed
            .wait_timeout(state, deadline - now)
            .unwrap_or_else(PoisonError::into_inner)
            .0;
    }
}

fn snapshot(run: &RetainedCommand, cursor: u64) -> DvcPayload {
    let state = lock(&run.shared.state);
    if cursor > state.output.end {
        return err(
            DvcErrorCode::InvalidRequest,
            format!(
                "cursor {cursor} is beyond the output end {}",
                state.output.end
            ),
        );
    }
    let (gap, stdout, stderr) = state.output.read_from(cursor);
    DvcPayload::Ok {
        result: json!({
            "runId": run.run_id,
            "elevation": run.elevation,
            "running": state.running(),
            "timedOut": state.timed_out,
            "exitCode": state.exit_code,
            "stdout": stdout,
            "stderr": stderr,
            "cursor": state.output.end,
            "gap": gap,
            "outputComplete": state.output_complete(),
            "outputError": state.output_error,
            "cleanup": state.cleanup.as_str(),
            "observationError": state.observation_error,
        }),
    }
}

fn bounded_ms(requested: u32, default: u32, max: u32) -> Duration {
    let ms = if requested == 0 { default } else { requested };
    Duration::from_millis(u64::from(ms.min(max)))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn not_found(run_id: &str) -> DvcPayload {
    err(
        DvcErrorCode::NotFound,
        format!("command run {run_id} not found"),
    )
}

fn err(code: DvcErrorCode, message: impl Into<String>) -> DvcPayload {
    DvcPayload::Error {
        code,
        message: message.into(),
    }
}
