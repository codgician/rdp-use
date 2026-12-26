import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { FormEvent, ReactNode, UIEvent } from "react";
import {
  AddRegular,
  ArrowClockwiseRegular,
  ArrowDownRegular,
  BotRegular,
  DismissRegular,
  HandLeftRegular,
  SendRegular,
} from "@fluentui/react-icons";
import type { ViewerApi } from "../api";
import ui from "../styles/primitives.module.css";
import { DVC_CHANNEL_CONTROL } from "../types";
import type { TerminalHolder, TerminalReadResult, TerminalSummary } from "../types";
import { shortTargetName, useWorkbench } from "../WorkbenchContext";
import styles from "./TerminalsPanel.module.css";

const POLL_INTERVAL_MS = 350;
const METADATA_POLL_INTERVAL_MS = 3000;
const FOLLOW_THRESHOLD_PX = 24;
const MAX_OUTPUT_CHARS = 200_000;
const NEW_TERMINAL_SIZE = { cols: 100, rows: 28 };
const CTRL_C = String.fromCharCode(3);
const RECOVERABLE_CODES: Readonly<Record<string, true>> = {
  stale_epoch: true,
  authority_denied: true,
  conflict: true,
  not_found: true,
};

const ESC = String.fromCharCode(27);
const BEL = String.fromCharCode(7);
// CSI, OSC (BEL or ST terminated), and two-byte escape sequences emitted by ConPTY.
const ANSI_SEQUENCE = new RegExp(
  `${ESC}\\[[0-?]*[ -/]*[@-~]|${ESC}\\][^${BEL}${ESC}]*(?:${BEL}|${ESC}\\\\)|${ESC}[@-Z\\\\-_]`,
  "g",
);
// Remaining C0 controls except tab and newline (carriage returns are normalized first).
const CONTROL_CHARS = new RegExp(
  `[${String.fromCharCode(0)}-${String.fromCharCode(8)}${String.fromCharCode(11)}-${String.fromCharCode(31)}${String.fromCharCode(127)}]`,
  "g",
);

type LoadState = "idle" | "loading" | "ready" | "error";

interface OutputBuffer {
  cursor: number;
  text: string;
  gap: boolean;
}

interface Notice {
  tone: "warn" | "error";
  text: string;
}

/** Immutable snapshot of the session an async operation was started against. */
interface SessionContext {
  readonly api: ViewerApi;
  readonly targetId: string;
  readonly generation: number;
  readonly sessionKey: string;
}

class DvcError extends Error {
  constructor(readonly code: string, message: string) {
    super(message);
    this.name = "DvcError";
  }
}

async function controlOp<T>(
  ctx: SessionContext,
  op: Record<string, unknown>,
  signal?: AbortSignal,
  requestId?: string,
): Promise<T> {
  const response = await ctx.api.dvcCall<T>(ctx.targetId, DVC_CHANNEL_CONTROL, op, requestId, signal);
  if (response.status !== "ok" || response.result === undefined) {
    throw new DvcError(response.code ?? "internal", response.message ?? "Companion DVC call failed.");
  }
  return response.result;
}

function describe(error: unknown): string {
  if (error instanceof DvcError) return `${error.message} (${error.code})`;
  if (error instanceof Error) return error.message;
  return "Companion request failed.";
}

/** Resolves after `ms`, on abort, or as soon as the armed wake callback is invoked. */
function sleep(ms: number, signal: AbortSignal, onArm?: (wake: () => void) => void): Promise<void> {
  return new Promise((resolve) => {
    if (signal.aborted) {
      resolve();
      return;
    }
    const finish = () => {
      window.clearTimeout(timer);
      signal.removeEventListener("abort", finish);
      resolve();
    };
    const timer = window.setTimeout(finish, ms);
    signal.addEventListener("abort", finish, { once: true });
    onArm?.(finish);
  });
}

export function TerminalsPanel() {
  const { api, focusedSession } = useWorkbench();
  const connected = focusedSession?.state === "connected";
  const liveTarget = connected ? focusedSession?.targetId : undefined;
  const generation = focusedSession?.generation;
  const sessionKey = focusedSession ? `${focusedSession.targetId}:${focusedSession.generation}` : "";

  const session = useMemo<SessionContext | undefined>(
    () => (api && liveTarget !== undefined && generation !== undefined
      ? { api, targetId: liveTarget, generation, sessionKey }
      : undefined),
    [api, liveTarget, generation, sessionKey],
  );

  const [terminals, setTerminals] = useState<TerminalSummary[]>([]);
  const [loadState, setLoadState] = useState<LoadState>("idle");
  const [loadError, setLoadError] = useState("");
  const [notice, setNotice] = useState<Notice | undefined>(undefined);
  const [readError, setReadError] = useState("");
  const [selectedId, setSelectedId] = useState<string | undefined>(undefined);
  const [creating, setCreating] = useState(false);
  const [pending, setPending] = useState(false);
  const [drafts, setDrafts] = useState<Readonly<Record<string, string>>>({});
  const [output, setOutput] = useState<OutputBuffer | undefined>(undefined);
  const [following, setFollowing] = useState(true);

  const sessionKeyRef = useRef(sessionKey);
  // Monotonic list revision: bumped per list request and per successful mutation so an
  // older list response can never overwrite newer local state.
  const listRevisionRef = useRef(0);
  // Per-terminal resumable output cursors for the current session (never persisted).
  const buffersRef = useRef(new Map<string, OutputBuffer>());
  const wakeReadRef = useRef<(() => void) | undefined>(undefined);
  const followingRef = useRef(true);
  const outputRef = useRef<HTMLPreElement>(null);

  // A new target or a reconnect (generation advance) starts from a clean slate; guest
  // terminals keep running and are re-listed for the new session.
  useEffect(() => {
    sessionKeyRef.current = sessionKey;
    listRevisionRef.current += 1;
    buffersRef.current = new Map();
    wakeReadRef.current = undefined;
    followingRef.current = true;
    setTerminals([]);
    setSelectedId(undefined);
    setOutput(undefined);
    setDrafts({});
    setNotice(undefined);
    setReadError("");
    setLoadError("");
    setLoadState("idle");
    setPending(false);
    setCreating(false);
    setFollowing(true);
  }, [sessionKey]);

  const loadTerminals = useCallback(async (ctx: SessionContext, signal?: AbortSignal, background = false) => {
    listRevisionRef.current += 1;
    const revision = listRevisionRef.current;
    const fresh = () =>
      !signal?.aborted && sessionKeyRef.current === ctx.sessionKey && listRevisionRef.current === revision;
    if (!background) setLoadState("loading");
    try {
      const result = await controlOp<{ terminals: TerminalSummary[] }>(ctx, { type: "terminal_list" }, signal);
      if (!fresh()) return;
      const known = new Set(result.terminals.map((terminal) => terminal.terminalId));
      for (const terminalId of [...buffersRef.current.keys()]) {
        if (!known.has(terminalId)) buffersRef.current.delete(terminalId);
      }
      setTerminals(result.terminals);
      setLoadError("");
      setLoadState("ready");
    } catch (error) {
      if (!fresh()) return;
      setLoadError(describe(error));
      setLoadState("error");
    }
  }, []);

  // Initial list plus a slow, visibility-aware metadata sync so terminals created, closed,
  // or re-granted by agents appear without a manual refresh.
  useEffect(() => {
    if (!session) return;
    const controller = new AbortController();
    const { signal } = controller;
    const run = async () => {
      await loadTerminals(session, signal);
      while (!signal.aborted) {
        await sleep(METADATA_POLL_INTERVAL_MS, signal);
        if (signal.aborted) return;
        if (document.visibilityState === "visible") await loadTerminals(session, signal, true);
      }
    };
    void run();
    return () => controller.abort();
  }, [session, loadTerminals]);

  useEffect(() => {
    if (selectedId && terminals.some((terminal) => terminal.terminalId === selectedId)) return;
    const next = terminals.find((terminal) => !terminal.closed) ?? terminals[0];
    setSelectedId(next?.terminalId);
  }, [terminals, selectedId]);

  const selected = terminals.find((terminal) => terminal.terminalId === selectedId);
  const selectedClosed = selected?.closed ?? true;
  const draft = selectedId ? (drafts[selectedId] ?? "") : "";

  const markClosed = useCallback((terminalId: string) => {
    setTerminals((prev) => prev.map((terminal) =>
      terminal.terminalId === terminalId && !terminal.closed ? { ...terminal, closed: true } : terminal));
  }, []);

  /** Reads once from the terminal's cursor; resolves `true` when polling should stop. */
  const readOnce = useCallback(async (ctx: SessionContext, terminalId: string, signal: AbortSignal) => {
    const buffer = buffersRef.current.get(terminalId);
    try {
      const result = await controlOp<TerminalReadResult>(
        ctx, { type: "terminal_read", terminalId, cursor: buffer?.cursor ?? 0 }, signal,
      );
      if (signal.aborted || sessionKeyRef.current !== ctx.sessionKey) return true;
      // Only apply against the exact buffer this read started from; never regress the cursor.
      if (buffersRef.current.get(terminalId) !== buffer) return false;
      const gap = (buffer?.gap ?? false) || result.gap;
      if (!buffer || result.data || result.cursor !== buffer.cursor || gap !== buffer.gap) {
        const next = {
          cursor: result.cursor,
          gap,
          text: ((buffer?.text ?? "") + result.data).slice(-MAX_OUTPUT_CHARS),
        };
        buffersRef.current.set(terminalId, next);
        setOutput(next);
      }
      setReadError("");
      if (result.closed) markClosed(terminalId);
      return result.closed;
    } catch (error) {
      if (signal.aborted || sessionKeyRef.current !== ctx.sessionKey) return true;
      setReadError(describe(error));
      return false;
    }
  }, [markClosed]);

  // Selection change: show the resumed buffer, drop the previous read error, follow the tail.
  useEffect(() => {
    setOutput(selectedId ? buffersRef.current.get(selectedId) : undefined);
    setReadError("");
    followingRef.current = true;
    setFollowing(true);
  }, [selectedId]);

  // Sequential, non-overlapping read loop for the selected terminal.
  useEffect(() => {
    if (!session || !selectedId) return;
    const controller = new AbortController();
    const { signal } = controller;
    const run = async () => {
      while (!signal.aborted) {
        const stop = await readOnce(session, selectedId, signal);
        if (stop || selectedClosed || signal.aborted) return;
        let armed: (() => void) | undefined;
        await sleep(POLL_INTERVAL_MS, signal, (wake) => {
          armed = wake;
          wakeReadRef.current = wake;
        });
        if (wakeReadRef.current === armed) wakeReadRef.current = undefined;
      }
    };
    void run();
    return () => controller.abort();
  }, [session, selectedId, selectedClosed, readOnce]);

  const displayText = useMemo(
    () => (output?.text ?? "").replace(ANSI_SEQUENCE, "").replace(/\r\n?/g, "\n").replace(CONTROL_CHARS, ""),
    [output?.text],
  );

  useEffect(() => {
    const element = outputRef.current;
    if (!element || !displayText || !followingRef.current) return;
    element.scrollTop = element.scrollHeight;
  }, [displayText]);

  function handleOutputScroll(event: UIEvent<HTMLPreElement>) {
    const element = event.currentTarget;
    const atBottom = element.scrollHeight - element.scrollTop - element.clientHeight <= FOLLOW_THRESHOLD_PX;
    if (atBottom === followingRef.current) return;
    followingRef.current = atBottom;
    setFollowing(atBottom);
  }

  function jumpToLatest() {
    followingRef.current = true;
    setFollowing(true);
    const element = outputRef.current;
    if (element) element.scrollTop = element.scrollHeight;
  }

  function isCurrent(ctx: SessionContext) {
    return sessionKeyRef.current === ctx.sessionKey;
  }

  /** Invalidates list responses issued before a successful mutation, then reconciles with the guest. */
  function afterMutation(ctx: SessionContext) {
    listRevisionRef.current += 1;
    void loadTerminals(ctx, undefined, true);
  }

  async function perform(ctx: SessionContext, action: () => Promise<void>) {
    setPending(true);
    setNotice(undefined);
    try {
      await action();
    } catch (error) {
      if (!isCurrent(ctx)) return;
      if (error instanceof DvcError && Object.hasOwn(RECOVERABLE_CODES, error.code)) {
        setNotice({ tone: "warn", text: `${describe(error)} — refreshing terminal list.` });
        void loadTerminals(ctx, undefined, true);
      } else {
        setNotice({ tone: "error", text: describe(error) });
      }
    } finally {
      if (isCurrent(ctx)) setPending(false);
    }
  }

  async function createTerminal() {
    const ctx = session;
    if (!ctx) return;
    setCreating(true);
    setNotice(undefined);
    try {
      const created = await controlOp<Omit<TerminalSummary, "closed">>(
        ctx, { type: "terminal_create", ...NEW_TERMINAL_SIZE }, undefined, crypto.randomUUID(),
      );
      if (!isCurrent(ctx)) return;
      afterMutation(ctx);
      setTerminals((prev) => [
        ...prev.filter((terminal) => terminal.terminalId !== created.terminalId),
        { ...created, closed: false },
      ]);
      setSelectedId(created.terminalId);
      setLoadState("ready");
    } catch (error) {
      if (isCurrent(ctx)) setNotice({ tone: "error", text: `Could not create terminal: ${describe(error)}` });
    } finally {
      if (isCurrent(ctx)) setCreating(false);
    }
  }

  function toggleControl(terminal: TerminalSummary) {
    const ctx = session;
    if (!ctx) return;
    const { terminalId } = terminal;
    const holder: TerminalHolder = terminal.holder === "human" ? "agent" : "human";
    void perform(ctx, async () => {
      const result = await controlOp<{ terminalId: string; holder: TerminalHolder; epoch: number }>(
        ctx, { type: "terminal_control", terminalId, holder },
      );
      if (!isCurrent(ctx)) return;
      afterMutation(ctx);
      setTerminals((prev) => prev.map((entry) => entry.terminalId === result.terminalId
        ? { ...entry, holder: result.holder, epoch: result.epoch }
        : entry));
    });
  }

  function closeTerminal(terminal: TerminalSummary) {
    const ctx = session;
    if (!ctx) return;
    const { terminalId, epoch } = terminal;
    void perform(ctx, async () => {
      await controlOp(ctx, { type: "terminal_close", terminalId, epoch });
      if (!isCurrent(ctx)) return;
      afterMutation(ctx);
      markClosed(terminalId);
    });
  }

  function sendInput(terminal: TerminalSummary, data: string, submittedDraft?: string) {
    const ctx = session;
    if (!ctx) return;
    const { terminalId, epoch } = terminal;
    void perform(ctx, async () => {
      await controlOp(ctx, { type: "terminal_input", terminalId, epoch, data });
      if (!isCurrent(ctx)) return;
      if (submittedDraft !== undefined) {
        // Clear only the originating terminal's draft, and only if it was not edited meanwhile.
        setDrafts((prev) => {
          if (prev[terminalId] !== submittedDraft) return prev;
          const { [terminalId]: _sent, ...rest } = prev;
          return rest;
        });
      }
      wakeReadRef.current?.();
    });
  }

  function updateDraft(value: string) {
    if (!selectedId) return;
    const terminalId = selectedId;
    setDrafts((prev) => ({ ...prev, [terminalId]: value }));
  }

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!selected) return;
    sendInput(selected, `${draft}\r\n`, draft);
  }

  const canWrite = Boolean(session && selected && !selected.closed && selected.holder === "human");
  const busy = pending || creating;

  let body: ReactNode;
  if (!focusedSession) {
    body = (
      <p className={ui.emptyState} data-testid="terminals-empty">
        Focus or open a session to attach to guest ConPTY terminals.
      </p>
    );
  } else if (!connected) {
    body = (
      <p className={ui.emptyState} data-testid="terminals-empty">
        Session is {focusedSession.state}. Guest terminals become available once it is connected.
      </p>
    );
  } else if (loadState === "error" && terminals.length === 0) {
    body = (
      <p className={ui.notice} role="alert" data-testid="terminals-error">
        Companion unavailable: {loadError}
      </p>
    );
  } else if (terminals.length === 0) {
    body = loadState === "ready" ? (
      <p className={ui.emptyState} data-testid="terminals-empty">
        No interactive ConPTY terminal is open on {shortTargetName(focusedSession.targetId)}. Click New
        terminal to start one; it keeps running when you switch sessions.
      </p>
    ) : (
      <p className={ui.emptyState} role="status" data-testid="terminals-loading">
        Loading guest terminals…
      </p>
    );
  } else {
    body = (
      <>
        {loadState === "error" && (
          <p className={ui.notice} role="alert" data-testid="terminals-error">
            Companion unavailable: {loadError}
          </p>
        )}
        <ul className={styles.terminalList} aria-label="Guest terminals" data-testid="terminal-list">
          {terminals.map((terminal) => {
            const active = terminal.terminalId === selectedId;
            return (
              <li key={terminal.terminalId}>
                <button
                  type="button"
                  className={styles.terminalButton}
                  aria-pressed={active}
                  data-testid="terminal-item"
                  onClick={() => setSelectedId(terminal.terminalId)}
                >
                  <span className={`${styles.terminalId} ${ui.mono}`}>{terminal.terminalId.slice(0, 8)}</span>
                  <span className={`${ui.muted} ${ui.tabular}`}>
                    {terminal.cols}×{terminal.rows}
                  </span>
                  {terminal.closed && <span className={ui.badge}>Closed</span>}
                </button>
              </li>
            );
          })}
        </ul>
        {selected && (
          <div className={styles.statusBar} data-testid="terminal-status">
            <div className={ui.commandGroup}>
              <span
                className={ui.badge}
                data-tone={selected.holder === "human" ? "warn" : undefined}
                data-testid="terminal-holder"
              >
                {selected.holder === "human" ? <HandLeftRegular fontSize={12} /> : <BotRegular fontSize={12} />}
                {selected.holder === "human" ? "Human" : "Agent"}
              </span>
              <span className={`${ui.muted} ${ui.tabular}`} data-testid="terminal-epoch">
                epoch {selected.epoch}
              </span>
              {selected.closed && <span className={ui.badge}>Closed</span>}
            </div>
            <div className={ui.commandGroup}>
              <button
                type="button"
                className={selected.holder === "human" ? undefined : ui.primaryButton}
                data-testid="terminal-control-toggle"
                disabled={busy || selected.closed}
                onClick={() => toggleControl(selected)}
              >
                {selected.holder === "human" ? "Release to agent" : "Take control"}
              </button>
              <button
                type="button"
                className={ui.dangerButton}
                data-testid="terminal-close"
                disabled={busy || !canWrite}
                onClick={() => closeTerminal(selected)}
              >
                <DismissRegular fontSize={14} />
                Close terminal
              </button>
            </div>
          </div>
        )}
        {output?.gap && (
          <p className={ui.notice} data-tone="warn" role="status">
            Earlier output was trimmed by the guest buffer; showing the most recent output.
          </p>
        )}
        {readError && (
          <p className={ui.notice} data-tone="warn" role="status" data-testid="terminal-read-error">
            Could not read terminal output: {readError}
          </p>
        )}
        <div className={styles.outputFrame}>
          <pre
            ref={outputRef}
            className={styles.output}
            role="log"
            aria-live="polite"
            aria-label="Terminal output"
            data-testid="terminal-output"
            onScroll={handleOutputScroll}
          >
            {displayText || (selected?.closed ? "Terminal exited." : "Waiting for output…")}
          </pre>
          {!following && (
            <button
              type="button"
              className={`${ui.quietButton} ${styles.jumpButton}`}
              data-testid="terminal-jump-latest"
              onClick={jumpToLatest}
            >
              <ArrowDownRegular fontSize={14} />
              Jump to latest
            </button>
          )}
        </div>
        {selected && !selected.closed && selected.holder === "agent" && (
          <p className={ui.muted} data-testid="terminal-input-hint">
            Agent holds writer grant — click Take control to type.
          </p>
        )}
        <form className={styles.inputBar} onSubmit={submit} aria-label="Terminal input">
          <input
            className={`${styles.inputLine} ${ui.mono}`}
            type="text"
            aria-label="Command line"
            placeholder={canWrite ? "Type a command and press Enter" : "Input disabled"}
            autoComplete="off"
            spellCheck={false}
            value={draft}
            onChange={(event) => updateDraft(event.target.value)}
            disabled={!canWrite || pending}
            data-testid="terminal-input"
          />
          <button type="submit" className={ui.primaryButton} disabled={!canWrite || pending}>
            <SendRegular fontSize={14} />
            Send
          </button>
          <button
            type="button"
            title="Send Ctrl+C interrupt"
            disabled={!canWrite || pending || !selected}
            onClick={() => {
              if (selected) sendInput(selected, CTRL_C);
            }}
          >
            Ctrl+C
          </button>
        </form>
      </>
    );
  }

  return (
    <div className={ui.panel} data-testid="terminals-panel">
      <div className={`${ui.commandBar} ${styles.commandBar}`}>
        <div className={ui.commandGroup}>
          <span className={ui.sectionLabel}>ConPTY Terminals</span>
          <span className={`${ui.badge} ${ui.mono}`}>
            {focusedSession ? shortTargetName(focusedSession.targetId) : "No session"}
          </span>
        </div>
        <div className={ui.commandGroup}>
          <button
            type="button"
            className={ui.quietButton}
            onClick={() => {
              if (session) void loadTerminals(session);
            }}
            disabled={!session || loadState === "loading"}
          >
            <ArrowClockwiseRegular fontSize={14} />
            Refresh
          </button>
          <button
            type="button"
            className={ui.primaryButton}
            onClick={() => void createTerminal()}
            disabled={!session || creating}
            aria-busy={creating}
          >
            <AddRegular fontSize={14} />
            {creating ? "Creating…" : "New terminal"}
          </button>
        </div>
      </div>
      <div className={ui.paneBody}>
        {notice && (
          <p className={ui.notice} data-tone={notice.tone === "warn" ? "warn" : undefined} role="alert">
            {notice.text}
          </p>
        )}
        {body}
      </div>
    </div>
  );
}
