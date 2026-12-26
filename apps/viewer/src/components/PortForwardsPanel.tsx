import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { FormEvent, ReactNode } from "react";
import { ArrowClockwiseRegular, ArrowForwardRegular, DismissRegular } from "@fluentui/react-icons";
import type { ViewerApi } from "../api";
import ui from "../styles/primitives.module.css";
import type { PortForwardSummary } from "../types";
import { shortTargetName, useWorkbench } from "../WorkbenchContext";
import styles from "./PortForwardsPanel.module.css";

const METADATA_POLL_INTERVAL_MS = 3000;

type LoadState = "idle" | "loading" | "ready" | "error";

/** Immutable snapshot of the session an async operation was started against. */
interface SessionContext {
  readonly api: ViewerApi;
  readonly targetId: string;
  readonly generation: number;
  readonly sessionKey: string;
}

const NO_IDS: ReadonlySet<string> = new Set();

function parsePort(value: string): number | undefined {
  const port = Number(value);
  return Number.isInteger(port) && port >= 1 && port <= 65535 ? port : undefined;
}

function errorText(error: unknown, fallback: string): string {
  return error instanceof Error ? error.message : fallback;
}

/** Resolves after `ms` or on abort. */
function sleep(ms: number, signal: AbortSignal): Promise<void> {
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
  });
}

export function PortForwardsPanel() {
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

  const [forwards, setForwards] = useState<PortForwardSummary[]>([]);
  const [loadState, setLoadState] = useState<LoadState>("idle");
  const [listError, setListError] = useState("");
  const [mutationNotice, setMutationNotice] = useState("");
  const [remotePort, setRemotePort] = useState("");
  const [localPort, setLocalPort] = useState("");
  const [submitting, setSubmitting] = useState(false);
  const [closingIds, setClosingIds] = useState<ReadonlySet<string>>(NO_IDS);

  const sessionKeyRef = useRef(sessionKey);
  // Monotonic list revision: bumped per list request and per successful mutation so an
  // older list response can never overwrite newer local state.
  const listRevisionRef = useRef(0);

  useEffect(() => {
    sessionKeyRef.current = sessionKey;
    listRevisionRef.current += 1;
    setForwards([]);
    setLoadState("idle");
    setListError("");
    setMutationNotice("");
    setRemotePort("");
    setLocalPort("");
    setSubmitting(false);
    setClosingIds(NO_IDS);
  }, [sessionKey]);

  const loadForwards = useCallback(async (ctx: SessionContext, signal?: AbortSignal, background = false) => {
    listRevisionRef.current += 1;
    const revision = listRevisionRef.current;
    const fresh = () =>
      !signal?.aborted && sessionKeyRef.current === ctx.sessionKey && listRevisionRef.current === revision;
    if (!background) setLoadState("loading");
    try {
      const { portForwards } = await ctx.api.listPortForwards(ctx.targetId, signal);
      if (!fresh()) return;
      setForwards(portForwards);
      setListError("");
      setLoadState("ready");
    } catch (error) {
      if (!fresh()) return;
      setListError(errorText(error, "Could not list port forwards."));
      setLoadState("error");
    }
  }, []);

  // Initial list plus a slow, visibility-aware sync so forwards opened or closed via MCP
  // appear without a manual refresh.
  useEffect(() => {
    if (!session) return;
    const controller = new AbortController();
    const { signal } = controller;
    const run = async () => {
      await loadForwards(session, signal);
      while (!signal.aborted) {
        await sleep(METADATA_POLL_INTERVAL_MS, signal);
        if (signal.aborted) return;
        if (document.visibilityState === "visible") await loadForwards(session, signal, true);
      }
    };
    void run();
    return () => controller.abort();
  }, [session, loadForwards]);

  function isCurrent(ctx: SessionContext) {
    return sessionKeyRef.current === ctx.sessionKey;
  }

  /** Invalidates list responses issued before a successful mutation, then reconciles with the daemon. */
  function afterMutation(ctx: SessionContext) {
    listRevisionRef.current += 1;
    void loadForwards(ctx, undefined, true);
  }

  async function openForward(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const ctx = session;
    if (!ctx) return;
    const remoteText = remotePort;
    const localText = localPort;
    const remote = parsePort(remoteText);
    const local = localText.trim() ? parsePort(localText) : undefined;
    if (remote === undefined || (localText.trim() && local === undefined)) {
      setMutationNotice("Ports must be whole numbers between 1 and 65535.");
      return;
    }
    setSubmitting(true);
    setMutationNotice("");
    try {
      const forward = await ctx.api.openPortForward(ctx.targetId, remote, local);
      if (!isCurrent(ctx)) return;
      afterMutation(ctx);
      setForwards((prev) => [...prev.filter((entry) => entry.id !== forward.id), forward]);
      // Clear only drafts the user has not edited since submitting.
      setRemotePort((prev) => (prev === remoteText ? "" : prev));
      setLocalPort((prev) => (prev === localText ? "" : prev));
    } catch (error) {
      if (isCurrent(ctx)) setMutationNotice(errorText(error, "Could not open port forward."));
    } finally {
      if (isCurrent(ctx)) setSubmitting(false);
    }
  }

  async function closeForward(id: string) {
    const ctx = session;
    if (!ctx) return;
    setClosingIds((prev) => new Set(prev).add(id));
    setMutationNotice("");
    try {
      await ctx.api.closePortForward(ctx.targetId, id);
      if (!isCurrent(ctx)) return;
      afterMutation(ctx);
      setForwards((prev) => prev.filter((entry) => entry.id !== id));
    } catch (error) {
      if (!isCurrent(ctx)) return;
      setMutationNotice(errorText(error, "Could not close port forward."));
      void loadForwards(ctx, undefined, true);
    } finally {
      if (isCurrent(ctx)) {
        setClosingIds((prev) => {
          if (!prev.has(id)) return prev;
          const next = new Set(prev);
          next.delete(id);
          return next;
        });
      }
    }
  }

  let body: ReactNode;
  if (!focusedSession) {
    body = (
      <p className={ui.emptyState} data-testid="forwards-empty">
        Focus or open a session to manage loopback port forwards.
      </p>
    );
  } else if (!connected) {
    body = (
      <p className={ui.emptyState} data-testid="forwards-empty">
        Session is {focusedSession.state}. Port forwards can be managed once it is connected.
      </p>
    );
  } else {
    let listing: ReactNode;
    if (forwards.length > 0) {
      listing = (
        <ul className={styles.list} aria-label="Active port forwards" data-testid="forward-list">
          {forwards.map((forward) => (
            <li key={forward.id} className={styles.item}>
              <div className={styles.meta}>
                <span className={`${styles.route} ${ui.mono}`}>
                  127.0.0.1:{forward.localPort} → guest 127.0.0.1:{forward.remotePort}
                </span>
                <span className={`${ui.badge} ${ui.mono}`}>#{forward.id}</span>
              </div>
              <button
                type="button"
                aria-label={`Close forward ${forward.id}`}
                onClick={() => void closeForward(forward.id)}
                disabled={closingIds.has(forward.id)}
                aria-busy={closingIds.has(forward.id)}
              >
                <DismissRegular fontSize={14} />
                {closingIds.has(forward.id) ? "Closing…" : "Close"}
              </button>
            </li>
          ))}
        </ul>
      );
    } else if (loadState === "ready") {
      listing = (
        <p className={ui.emptyState} data-testid="forwards-empty">
          No loopback port forwards are active for {shortTargetName(focusedSession.targetId)}.
        </p>
      );
    } else if (loadState !== "error") {
      listing = (
        <p className={ui.emptyState} role="status" data-testid="forwards-loading">
          Loading port forwards…
        </p>
      );
    }
    body = (
      <>
        <form className={styles.form} onSubmit={(event) => void openForward(event)} data-testid="forward-form">
          <div className={styles.field}>
            <label className={styles.fieldLabel} htmlFor="forward-remote-port">Guest port (127.0.0.1)</label>
            <input
              id="forward-remote-port"
              className={ui.tabular}
              type="number"
              inputMode="numeric"
              min={1}
              max={65535}
              required
              placeholder="9222"
              value={remotePort}
              onChange={(event) => setRemotePort(event.target.value)}
              disabled={submitting}
            />
          </div>
          <div className={styles.field}>
            <label className={styles.fieldLabel} htmlFor="forward-local-port">Host port (127.0.0.1)</label>
            <input
              id="forward-local-port"
              className={ui.tabular}
              type="number"
              inputMode="numeric"
              min={1}
              max={65535}
              placeholder="auto"
              value={localPort}
              onChange={(event) => setLocalPort(event.target.value)}
              disabled={submitting}
            />
          </div>
          <button type="submit" className={`${ui.primaryButton} ${styles.submit}`} disabled={submitting || !remotePort}>
            <ArrowForwardRegular fontSize={14} />
            {submitting ? "Forwarding…" : "Forward"}
          </button>
        </form>
        <p className={ui.muted}>Loopback 127.0.0.1 only · payloads are never inspected or stored</p>
        {loadState === "error" && (
          <p className={ui.notice} role="alert" data-testid="forwards-error">
            Port forward listing unavailable: {listError}
            {forwards.length > 0 ? " Showing the last known forwards." : ""}
          </p>
        )}
        {listing}
      </>
    );
  }

  return (
    <div className={ui.panel} data-testid="forwards-panel">
      <div className={`${ui.commandBar} ${styles.commandBar}`}>
        <div className={ui.commandGroup}>
          <span className={ui.sectionLabel}>Loopback Port Forwards</span>
          <span className={`${ui.badge} ${ui.mono}`}>
            {focusedSession ? shortTargetName(focusedSession.targetId) : "No session"}
          </span>
        </div>
        <button
          type="button"
          className={ui.quietButton}
          onClick={() => {
            if (session) void loadForwards(session);
          }}
          disabled={!session || loadState === "loading"}
        >
          <ArrowClockwiseRegular fontSize={14} />
          Refresh
        </button>
      </div>
      <div className={ui.paneBody}>
        {mutationNotice && (
          <p className={ui.notice} role="alert" data-testid="forwards-notice">
            {mutationNotice}
          </p>
        )}
        {body}
      </div>
    </div>
  );
}
