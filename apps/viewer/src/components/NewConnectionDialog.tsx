import { useEffect, useRef, useState } from "react";
import { DismissRegular } from "@fluentui/react-icons";
import { ApiError } from "../api";
import ui from "../styles/primitives.module.css";
import type { ConnectProgress, ConnectStage, OpenSessionRequest, PendingCertificate, SessionConflict } from "../types";
import { useWorkbench } from "../WorkbenchContext";
import { CertificateConfirmation } from "./CertificateConfirmation";
import styles from "./ConnectionDialog.module.css";
import { DevBoxConnection } from "./DevBoxConnection";
import { DirectRdpConnection } from "./DirectRdpConnection";

type ProviderTab = "avd" | "direct";

const LAST_TAB_STORAGE_KEY = "rdp-use.new-connection.tab";

function readInitialTab(): ProviderTab {
  try {
    return window.localStorage.getItem(LAST_TAB_STORAGE_KEY) === "direct" ? "direct" : "avd";
  } catch {
    return "avd";
  }
}

const AVD_STAGES: Array<{ id: ConnectStage; label: string }> = [
  { id: "redeeming_token", label: "Gateway token" },
  { id: "resolving_workspace", label: "AVD workspace" },
  { id: "connecting_rdp", label: "FreeRDP & AAD" },
  { id: "finalizing_session", label: "Desktop ready" },
];

const DIRECT_STAGES: Array<{ id: ConnectStage; label: string }> = [
  { id: "connecting_rdp", label: "TLS & RDP" },
  { id: "finalizing_session", label: "Desktop ready" },
];

interface PendingConflict {
  requested: OpenSessionRequest;
  conflict: SessionConflict;
}

interface UnconfirmedOpen {
  requested: OpenSessionRequest;
  certificate: PendingCertificate;
}

interface ActiveConnect {
  targetId: string;
  isAvd: boolean;
  startedAt: number;
}

interface NewConnectionDialogProps {
  open: boolean;
  onClose: () => void;
}

export function NewConnectionDialog({ open, onClose }: NewConnectionDialogProps) {
  const { api, online, busy, openSession } = useWorkbench();
  const dialogRef = useRef<HTMLDialogElement>(null);
  const connectAbortRef = useRef<AbortController | null>(null);
  const [tab, setTab] = useState<ProviderTab>(readInitialTab);
  const [error, setError] = useState("");
  const [pending, setPending] = useState<PendingConflict | null>(null);
  const [unconfirmed, setUnconfirmed] = useState<UnconfirmedOpen | null>(null);
  const [confirmForce, setConfirmForce] = useState(false);
  const [activeConnect, setActiveConnect] = useState<ActiveConnect | null>(null);
  const [progress, setProgress] = useState<ConnectProgress | null>(null);
  const [elapsedSec, setElapsedSec] = useState(0);

  useEffect(() => {
    const el = dialogRef.current;
    if (!el) return;
    if (open) {
      setError("");
      setPending(null);
      setUnconfirmed(null);
      setConfirmForce(false);
      if (!el.open) el.showModal();
    } else if (el.open) {
      connectAbortRef.current?.abort();
      connectAbortRef.current = null;
      setActiveConnect(null);
      setProgress(null);
      el.close();
    }
  }, [open]);

  useEffect(() => {
    if (!activeConnect) {
      setProgress(null);
      setElapsedSec(0);
      return;
    }
    const startedAt = activeConnect.startedAt;
    const tick = window.setInterval(() => {
      setElapsedSec(Math.max(0, (Date.now() - startedAt) / 1000));
    }, 200);
    let stopped = false;
    const poll = async () => {
      if (!api || stopped) return;
      try {
        const res = await api.connectProgress();
        if (stopped) return;
        const targetLower = activeConnect.targetId.toLowerCase();
        const match = res.inProgress.find(
          (entry) => entry.targetId.toLowerCase() === targetLower,
        );
        if (match) setProgress(match);
      } catch {
        // Ignore transient poll errors while connect is in flight.
      }
    };
    void poll();
    const poller = window.setInterval(() => {
      void poll();
    }, 350);
    return () => {
      stopped = true;
      window.clearInterval(tick);
      window.clearInterval(poller);
    };
  }, [activeConnect, api]);

  function selectTab(next: ProviderTab) {
    setTab(next);
    setError("");
    setPending(null);
    setConfirmForce(false);
    try {
      window.localStorage.setItem(LAST_TAB_STORAGE_KEY, next);
    } catch {
      // Ignore storage errors.
    }
  }

  function cancelConnect() {
    connectAbortRef.current?.abort();
    connectAbortRef.current = null;
    setActiveConnect(null);
    setProgress(null);
    setError("Connection cancelled.");
  }

  async function submitOpen(request: OpenSessionRequest) {
    setError("");
    connectAbortRef.current?.abort();
    const controller = new AbortController();
    connectAbortRef.current = controller;
    setActiveConnect({
      targetId: request.targetId,
      isAvd: request.targetId.startsWith("avd-devbox://"),
      startedAt: Date.now(),
    });
    setProgress(null);
    setElapsedSec(0);
    try {
      await openSession(request, controller.signal);
      setPending(null);
      setUnconfirmed(null);
      setConfirmForce(false);
      onClose();
    } catch (err) {
      if (controller.signal.aborted) return;
      if (err instanceof ApiError && err.conflict) {
        setPending({ requested: request, conflict: err.conflict });
        setConfirmForce(false);
      } else if (err instanceof ApiError && err.certificate) {
        setPending(null);
        setUnconfirmed({ requested: request, certificate: err.certificate });
      } else {
        setUnconfirmed(null);
        setError(err instanceof Error ? err.message : "Could not open session.");
      }
    } finally {
      if (connectAbortRef.current === controller) {
        connectAbortRef.current = null;
      }
      setActiveConnect(null);
      setProgress(null);
    }
  }

  if (!open) {
    return (
      <dialog
        ref={dialogRef}
        className={styles.dialog}
        data-testid="new-connection-dialog"
        aria-labelledby="new-conn-title"
      />
    );
  }

  return (
    // biome-ignore lint/a11y/useKeyWithClickEvents: native <dialog> handles Escape via onCancel; backdrop click dismisses modal
    <dialog
      ref={dialogRef}
      className={styles.dialog}
      data-testid="new-connection-dialog"
      aria-labelledby="new-conn-title"
      onCancel={(e) => {
        e.preventDefault();
        if (!busy) onClose();
      }}
      onClick={(e) => {
        if (e.target === dialogRef.current && !busy) onClose();
      }}
    >
      <div className={styles.head}>
        <h2 id="new-conn-title" className={styles.title}>New connection</h2>
        <button
          type="button"
          className={styles.closeBtn}
          onClick={onClose}
          disabled={busy}
          aria-label="Close dialog"
        >
          <DismissRegular fontSize={15} />
        </button>
      </div>

      {unconfirmed ? (
        <div className={styles.body}>
          <CertificateConfirmation
            key={unconfirmed.certificate.sha256}
            api={api}
            certificate={unconfirmed.certificate}
            busy={busy}
            dismissLabel="Back"
            confirmLabel={busy ? "Connecting…" : "Trust and connect"}
            onDismiss={() => setUnconfirmed(null)}
            onConfirmed={() => void submitOpen(unconfirmed.requested)}
          />
        </div>
      ) : !pending ? (
        <>
          <div className={styles.tabs} role="tablist" aria-label="Connection type">
            <button
              type="button"
              role="tab"
              aria-selected={tab === "avd"}
              className={styles.tab}
              data-active={tab === "avd"}
              onClick={() => selectTab("avd")}
            >
              AVD Dev Box
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={tab === "direct"}
              className={styles.tab}
              data-active={tab === "direct"}
              onClick={() => selectTab("direct")}
            >
              Direct RDP
            </button>
          </div>

          <div className={styles.body}>
            {!online && (
              <p className={ui.notice} role="alert">
                Local daemon is offline. Start rdp-use daemon and click Refresh in the top bar.
              </p>
            )}
            {error && (
              <p className={ui.notice} role="alert">{error}</p>
            )}
            {activeConnect && (
              <div className={styles.progressCard} role="status" aria-live="polite">
                <div className={styles.progressHead}>
                  <span className={styles.spinner} aria-hidden="true" />
                  <div className={styles.progressCopy}>
                    <strong>Connecting to {activeConnect.targetId}</strong>
                    <span className={styles.progressDetail}>
                      {progress?.detail ??
                        (activeConnect.isAvd
                          ? "Starting AVD Dev Box sign-in (typically takes 5–15s)…"
                          : "Opening Direct RDP connection…")}
                    </span>
                  </div>
                  <span className={`${ui.badge} ${ui.mono}`}>{elapsedSec.toFixed(1)}s</span>
                </div>
                <ol className={styles.stageSteps}>
                  {(activeConnect.isAvd ? AVD_STAGES : DIRECT_STAGES).map((step, idx, list) => {
                    const currentIdx = progress
                      ? list.findIndex((item) => item.id === progress.stage)
                      : 0;
                    const state =
                      idx < currentIdx ? "done" : idx === currentIdx ? "active" : "pending";
                    return (
                      <li key={step.id} className={styles.stageStep} data-state={state}>
                        {step.label}
                      </li>
                    );
                  })}
                </ol>
                <div className={styles.progressFoot}>
                  <span className={styles.hint}>
                    {activeConnect.isAvd
                      ? "Expected wait: 5–15 seconds while Entra, AVD gateway, and Windows logon complete."
                      : "Expected wait: 1–5 seconds for TLS and RDP handshake."}
                  </span>
                  <button type="button" onClick={cancelConnect}>
                    Cancel
                  </button>
                </div>
              </div>
            )}
            {tab === "avd" ? (
              <>
                <DevBoxConnection
                  api={api}
                  busy={busy || !online}
                  onConnect={submitOpen}
                  onError={setError}
                />
                <div className={styles.footer}>
                  <button type="button" onClick={onClose} disabled={busy}>
                    Cancel
                  </button>
                </div>
              </>
            ) : (
              <DirectRdpConnection
                busy={busy || !online}
                onConnect={submitOpen}
                onCancel={onClose}
                onError={setError}
              />
            )}
          </div>
        </>
      ) : (
        <div className={styles.body}>
          <div className={styles.tabBody}>
            <p className={ui.notice} role="alert">{pending.conflict.message}</p>
            <dl className={styles.conflictGrid}>
              <dt className={styles.conflictTerm}>Target</dt>
              <dd className={`${styles.conflictVal} ${ui.mono}`}>{pending.conflict.activeTargetId}</dd>
              <dt className={styles.conflictTerm}>Active user</dt>
              <dd className={styles.conflictVal}>{pending.conflict.activeUser}</dd>
              <dt className={styles.conflictTerm}>Requested</dt>
              <dd className={styles.conflictVal}>{pending.requested.user}</dd>
              <dt className={styles.conflictTerm}>Generation</dt>
              <dd className={`${styles.conflictVal} ${ui.mono}`}>{pending.conflict.generation}</dd>
            </dl>
            <label className={styles.checkbox}>
              <input
                type="checkbox"
                checked={confirmForce}
                onChange={(e) => setConfirmForce(e.target.checked)}
              />
              Replace the active session and disconnect {pending.conflict.activeUser}
            </label>
            <div className={styles.footer}>
              <button type="button" onClick={() => setPending(null)} disabled={busy}>
                Back
              </button>
              <button
                type="button"
                className={ui.primaryButton}
                disabled={!confirmForce || busy}
                onClick={() => void submitOpen({ ...pending.requested, force: true })}
              >
                {busy ? "Replacing…" : "Replace session"}
              </button>
            </div>
          </div>
        </div>
      )}
    </dialog>
  );
}
