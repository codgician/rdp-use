use std::collections::BTreeMap;

use rdp_use_protocol::dvc::{DvcErrorCode, DvcPayload, TerminalHolder};
use serde_json::json;
use uuid::Uuid;

#[cfg(windows)]
use crate::win32::ConPtyProcess;

pub struct TerminalSession {
    pub id: String,
    pub cols: u16,
    pub rows: u16,
    pub cwd: Option<String>,
    pub holder: TerminalHolder,
    pub epoch: u64,
    /// Query-free output ring: ingestion runs through `query_filter`, so cursors
    /// index sanitized bytes and every reader sees the same monotonic stream.
    pub output_buffer: String,
    pub cursor_base: u64,
    pub closed: bool,
    #[cfg_attr(windows, allow(dead_code))]
    query_filter: TerminalQueryFilter,
    #[cfg(windows)]
    conpty: Option<ConPtyProcess>,
}

/// Trusted daemon caller label for the human operator.
pub const LOCAL_OPERATOR_CALLER: &str = "local-operator";

/// Bounded mock output ring; overflow advances `cursor_base`.
#[cfg_attr(windows, allow(dead_code))]
const OUTPUT_BUFFER_LIMIT: usize = 512 * 1024;

fn is_local_operator(caller: &str) -> bool {
    caller == LOCAL_OPERATOR_CALLER
}

impl TerminalSession {
    #[cfg_attr(windows, allow(dead_code))]
    fn append_output(&mut self, data: &str) {
        let filtered = self.query_filter.push(data);
        self.output_buffer.push_str(&filtered);
        let len = self.output_buffer.len();
        if len <= OUTPUT_BUFFER_LIMIT {
            return;
        }
        let mut drop = len - OUTPUT_BUFFER_LIMIT;
        while !self.output_buffer.is_char_boundary(drop) {
            drop += 1;
        }
        self.output_buffer.drain(..drop);
        self.cursor_base += drop as u64;
    }
}

#[derive(Default)]
pub struct TerminalManager {
    sessions: BTreeMap<String, TerminalSession>,
}

impl TerminalManager {
    pub fn active_count(&self) -> usize {
        self.sessions
            .values()
            .filter(|t| {
                if t.closed {
                    return false;
                }
                #[cfg(windows)]
                if t.conpty.as_ref().is_some_and(ConPtyProcess::is_exited) {
                    return false;
                }
                true
            })
            .count()
    }

    pub fn create(&mut self, cols: u16, rows: u16, cwd: Option<String>) -> DvcPayload {
        if cols == 0 || rows == 0 {
            return err(
                DvcErrorCode::InvalidRequest,
                "terminal cols and rows must be > 0",
            );
        }
        #[cfg(windows)]
        let conpty = match ConPtyProcess::spawn(cols, rows, cwd.as_deref()) {
            Ok(p) => Some(p),
            Err(e) => {
                return err(
                    DvcErrorCode::IoError,
                    format!("failed to spawn Windows ConPTY terminal: {e}"),
                );
            }
        };

        let id = Uuid::new_v4().to_string();
        let session = TerminalSession {
            id: id.clone(),
            cols,
            rows,
            cwd,
            holder: TerminalHolder::Agent,
            epoch: 1,
            output_buffer: String::new(),
            cursor_base: 0,
            closed: false,
            query_filter: TerminalQueryFilter::default(),
            #[cfg(windows)]
            conpty,
        };
        self.sessions.insert(id.clone(), session);
        DvcPayload::Ok {
            result: json!({
                "terminalId": id,
                "cols": cols,
                "rows": rows,
                "holder": "agent",
                "epoch": 1,
            }),
        }
    }

    pub fn list(&self) -> DvcPayload {
        let items: Vec<_> = self
            .sessions
            .values()
            .map(|t| {
                #[cfg(windows)]
                let closed = t.closed || t.conpty.as_ref().is_some_and(ConPtyProcess::is_exited);
                #[cfg(not(windows))]
                let closed = t.closed;
                json!({
                    "terminalId": t.id,
                    "cols": t.cols,
                    "rows": t.rows,
                    "holder": t.holder,
                    "epoch": t.epoch,
                    "closed": closed,
                })
            })
            .collect();
        DvcPayload::Ok {
            result: json!({ "terminals": items }),
        }
    }

    /// Caller-aware grant change. Only the trusted `local-operator` (human) may take
    /// over (`Human`) or release a human grant back to the agent; any other caller
    /// can neither claim `Human` nor revoke it. Every accepted grant change advances
    /// `epoch` so stale writers are fenced.
    pub fn control(
        &mut self,
        terminal_id: &str,
        requested_holder: TerminalHolder,
        caller: &str,
    ) -> DvcPayload {
        let Some(term) = self.sessions.get_mut(terminal_id) else {
            return err(DvcErrorCode::NotFound, "terminal not found");
        };
        if term.closed {
            return err(DvcErrorCode::Conflict, "terminal is already closed");
        }
        if !is_local_operator(caller) {
            if requested_holder == TerminalHolder::Human {
                return err(
                    DvcErrorCode::AuthorityDenied,
                    "only the local operator may claim a human terminal control grant",
                );
            }
            if term.holder == TerminalHolder::Human {
                return err(
                    DvcErrorCode::AuthorityDenied,
                    "agent cannot revoke a human terminal control grant",
                );
            }
        }
        term.holder = requested_holder;
        term.epoch += 1;
        DvcPayload::Ok {
            result: json!({
                "terminalId": term.id,
                "holder": term.holder,
                "epoch": term.epoch,
            }),
        }
    }

    pub fn read(&self, terminal_id: &str, cursor: u64) -> DvcPayload {
        let Some(term) = self.sessions.get(terminal_id) else {
            return err(DvcErrorCode::NotFound, "terminal not found");
        };
        #[cfg(windows)]
        if let Some(pty) = &term.conpty {
            let (end, gap, exited, chunk, exit_code) = pty.read_since(cursor);
            return DvcPayload::Ok {
                result: json!({
                    "terminalId": term.id,
                    "cursor": end,
                    "gap": gap,
                    "closed": term.closed || exited,
                    "exitCode": exit_code,
                    "data": chunk,
                }),
            };
        }
        let end = term.cursor_base + term.output_buffer.len() as u64;
        let gap = cursor < term.cursor_base;
        let start = cursor.max(term.cursor_base);
        let rel = (start - term.cursor_base) as usize;
        let chunk = term.output_buffer.get(rel..).unwrap_or_default();
        DvcPayload::Ok {
            result: json!({
                "terminalId": term.id,
                "cursor": end,
                "gap": gap,
                "closed": term.closed,
                "data": chunk,
            }),
        }
    }

    pub fn input(&mut self, terminal_id: &str, epoch: u64, data: &str, caller: &str) -> DvcPayload {
        let Some(term) = self.sessions.get_mut(terminal_id) else {
            return err(DvcErrorCode::NotFound, "terminal not found");
        };
        if let Some(denied) = check_writer(term, epoch, caller) {
            return denied;
        }
        #[cfg(windows)]
        let written = if let Some(pty) = &term.conpty {
            match pty.write_input(data) {
                Ok(n) => n,
                Err(e) => {
                    return err(
                        DvcErrorCode::IoError,
                        format!("terminal input write failed: {e}"),
                    );
                }
            }
        } else {
            data.len()
        };
        #[cfg(not(windows))]
        let written = {
            // Mock backend: echo input so terminal_read round-trips live output.
            term.append_output(data);
            data.len()
        };

        DvcPayload::Ok {
            result: json!({
                "terminalId": term.id,
                "bytesAccepted": written,
                "epoch": term.epoch,
            }),
        }
    }

    pub fn resize(
        &mut self,
        terminal_id: &str,
        epoch: u64,
        cols: u16,
        rows: u16,
        caller: &str,
    ) -> DvcPayload {
        let Some(term) = self.sessions.get_mut(terminal_id) else {
            return err(DvcErrorCode::NotFound, "terminal not found");
        };
        if let Some(denied) = check_writer(term, epoch, caller) {
            return denied;
        }
        if cols == 0 || rows == 0 {
            return err(DvcErrorCode::InvalidRequest, "cols and rows must be > 0");
        }
        #[cfg(windows)]
        if let Some(pty) = &term.conpty
            && let Err(e) = pty.resize(cols, rows)
        {
            return err(
                DvcErrorCode::IoError,
                format!("terminal resize failed: {e}"),
            );
        }
        term.cols = cols;
        term.rows = rows;
        DvcPayload::Ok {
            result: json!({
                "terminalId": term.id,
                "cols": cols,
                "rows": rows,
                "epoch": term.epoch,
            }),
        }
    }

    pub fn close(&mut self, terminal_id: &str, epoch: u64, caller: &str) -> DvcPayload {
        let Some(term) = self.sessions.get_mut(terminal_id) else {
            return err(DvcErrorCode::NotFound, "terminal not found");
        };
        if term.epoch != epoch {
            return err(DvcErrorCode::StaleEpoch, "stale terminal writer epoch");
        }
        if term.holder == TerminalHolder::Human && !is_local_operator(caller) {
            return err(
                DvcErrorCode::AuthorityDenied,
                "terminal is held by the human operator",
            );
        }
        term.closed = true;
        #[cfg(windows)]
        if let Some(pty) = &mut term.conpty {
            pty.terminate();
        }
        DvcPayload::Ok {
            result: json!({
                "terminalId": term.id,
                "closed": true,
            }),
        }
    }
}

fn err(code: DvcErrorCode, message: impl Into<String>) -> DvcPayload {
    DvcPayload::Error {
        code,
        message: message.into(),
    }
}

/// Writer fencing shared by input/resize: open terminal, current epoch, and a
/// human grant honoured only for the trusted local operator.
fn check_writer(term: &TerminalSession, epoch: u64, caller: &str) -> Option<DvcPayload> {
    if term.closed {
        return Some(err(DvcErrorCode::Conflict, "terminal is closed"));
    }
    if term.epoch != epoch {
        return Some(err(
            DvcErrorCode::StaleEpoch,
            format!(
                "stale terminal writer epoch {epoch}; current is {}",
                term.epoch
            ),
        ));
    }
    if term.holder == TerminalHolder::Human && !is_local_operator(caller) {
        return Some(err(
            DvcErrorCode::AuthorityDenied,
            "terminal is held by the human operator",
        ));
    }
    None
}

const ESC: u8 = 0x1b;
const BEL: u8 = 0x07;

/// Longest incomplete escape sequence held back across chunk boundaries; a
/// longer unterminated sequence is released verbatim so malformed output can
/// never grow the hold-back buffer without bound.
const MAX_PENDING_ESCAPE: usize = 256;

/// Stream-safe query sanitizer: removes terminal *query* sequences (DSR, DA,
/// DECRQM, XTVERSION, XTWINOPS reports, OSC color/clipboard/status `?` queries,
/// DECRQSS/XTGETTCAP) so attaching a viewer never provokes reply storms.
/// Ordinary SGR/cursor sequences, OSC titles, and text pass through. An
/// incomplete trailing escape is held back until its terminator arrives in a
/// later chunk, so a query split across reads is still stripped whole.
#[derive(Debug, Default)]
pub struct TerminalQueryFilter {
    pending: String,
}

impl TerminalQueryFilter {
    /// Filters `chunk`, returning output that is final; a trailing incomplete
    /// escape (at most [`MAX_PENDING_ESCAPE`] bytes) is retained for the next call.
    pub fn push(&mut self, chunk: &str) -> String {
        let joined;
        let s = if self.pending.is_empty() {
            chunk
        } else {
            let mut held = std::mem::take(&mut self.pending);
            held.push_str(chunk);
            joined = held;
            joined.as_str()
        };
        let bytes = s.as_bytes();
        let mut out = String::with_capacity(s.len());
        let mut copied = 0;
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] != ESC {
                i += 1;
                continue;
            }
            match scan_escape(bytes, i) {
                Scan::Complete { end, query } => {
                    if query {
                        out.push_str(&s[copied..i]);
                        copied = end;
                    }
                    i = end;
                }
                Scan::Incomplete if bytes.len() - i <= MAX_PENDING_ESCAPE => {
                    out.push_str(&s[copied..i]);
                    self.pending.push_str(&s[i..]);
                    return out;
                }
                Scan::Incomplete | Scan::Invalid => i += 1,
            }
        }
        out.push_str(&s[copied..]);
        out
    }

    /// Releases any held-back incomplete escape verbatim (end of stream).
    pub fn finish(&mut self) -> String {
        std::mem::take(&mut self.pending)
    }
}

/// Single-shot form of [`TerminalQueryFilter`]: incomplete trailing sequences
/// pass through unchanged.
pub fn strip_terminal_queries(s: &str) -> String {
    let mut filter = TerminalQueryFilter::default();
    let mut out = filter.push(s);
    out.push_str(&filter.finish());
    out
}

enum Scan {
    /// Complete sequence with exclusive `end`; `query` marks a terminal query.
    Complete { end: usize, query: bool },
    /// Input ended before the sequence terminated.
    Incomplete,
    /// Not a recognized/well-formed sequence; passes through as text.
    Invalid,
}

/// Classifies the escape sequence starting at `start`. All delimiters are
/// ASCII, so returned offsets are always UTF-8 boundaries.
fn scan_escape(bytes: &[u8], start: usize) -> Scan {
    let body_start = start + 2;
    let Some(&kind) = bytes.get(start + 1) else {
        return Scan::Incomplete;
    };
    match kind {
        b'[' => {
            let mut j = body_start;
            while matches!(bytes.get(j), Some(0x30..=0x3f)) {
                j += 1;
            }
            let inter_start = j;
            while matches!(bytes.get(j), Some(0x20..=0x2f)) {
                j += 1;
            }
            let Some(&final_byte) = bytes.get(j) else {
                return Scan::Incomplete;
            };
            if !(0x40..=0x7e).contains(&final_byte) {
                return Scan::Invalid;
            }
            let params = &bytes[body_start..inter_start];
            let inter = &bytes[inter_start..j];
            Scan::Complete {
                end: j + 1,
                query: is_csi_query(params, inter, final_byte),
            }
        }
        b']' => match find_string_terminator(bytes, body_start, true) {
            Scan::Complete { end, .. } => {
                let body_end = if bytes[end - 1] == BEL {
                    end - 1
                } else {
                    end - 2
                };
                Scan::Complete {
                    end,
                    query: is_osc_query(&bytes[body_start..body_end]),
                }
            }
            other => other,
        },
        b'P' => match find_string_terminator(bytes, body_start, false) {
            Scan::Complete { end, .. } => {
                let body = &bytes[body_start..end - 2];
                Scan::Complete {
                    end,
                    query: body.starts_with(b"$q") || body.starts_with(b"+q"),
                }
            }
            other => other,
        },
        _ => Scan::Invalid,
    }
}

/// Finds the string terminator (ST = `ESC \`, or BEL when `allow_bel`) from
/// `from`. A bare `ESC` not followed by `\` aborts the string (`Invalid`).
fn find_string_terminator(bytes: &[u8], from: usize, allow_bel: bool) -> Scan {
    let mut j = from;
    while let Some(&b) = bytes.get(j) {
        match b {
            BEL if allow_bel => {
                return Scan::Complete {
                    end: j + 1,
                    query: false,
                };
            }
            ESC => {
                return match bytes.get(j + 1) {
                    Some(b'\\') => Scan::Complete {
                        end: j + 2,
                        query: false,
                    },
                    Some(_) => Scan::Invalid,
                    None => Scan::Incomplete,
                };
            }
            _ => j += 1,
        }
    }
    Scan::Incomplete
}

/// OSC query detection keyed on the numeric command code: only query-capable
/// commands (palette `4`, dynamic colors `10`–`19`, status `21`, clipboard
/// `52`, special colors `104`–`119`) with a `?` parameter are queries. Titles
/// (`0`, `1`, `2`) and every other command always pass through.
fn is_osc_query(body: &[u8]) -> bool {
    let mut parts = body.split(|&b| b == b';');
    let code = parts.next().unwrap_or_default();
    if code.is_empty() || code.len() > 3 || !code.iter().all(u8::is_ascii_digit) {
        return false;
    }
    let code: u16 = code
        .iter()
        .fold(0, |acc, &d| acc * 10 + u16::from(d - b'0'));
    let query_capable = matches!(code, 4 | 10..=19 | 21 | 52 | 104..=119);
    query_capable && parts.any(|param| param == b"?")
}

fn is_csi_query(params: &[u8], inter: &[u8], final_byte: u8) -> bool {
    match (inter, final_byte) {
        // DSR (CSI 5 n, CSI 6 n, CSI ? 6 n, ...) and Device Attributes (CSI c, CSI > c).
        ([], b'n' | b'c') => true,
        // DECRQM (CSI ? Ps $ p).
        (b"$", b'p') => true,
        // XTVERSION (CSI > q).
        ([], b'q') => params.starts_with(b">"),
        // XTWINOPS report requests.
        ([], b't') => {
            let first = params.split(|&b| b == b';').next().unwrap_or_default();
            matches!(
                first,
                b"11" | b"13" | b"14" | b"15" | b"16" | b"18" | b"19" | b"20" | b"21"
            )
        }
        _ => false,
    }
}
