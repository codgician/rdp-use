import { useState } from "react";
import { AddRegular } from "@fluentui/react-icons";
import ui from "../styles/primitives.module.css";
import { shortTargetName, useWorkbench } from "../WorkbenchContext";
import styles from "./SessionsPanel.module.css";

export function SessionsPanel() {
  const {
    online,
    busy,
    sessions,
    focusedTargetId,
    focusDesktopTab,
    showNewConnection,
    closeSession,
  } = useWorkbench();
  const [notice, setNotice] = useState("");

  async function close(targetId: string) {
    setNotice("");
    try {
      await closeSession(targetId);
    } catch (error) {
      setNotice(error instanceof Error ? error.message : "Could not close session.");
    }
  }

  return (
    <div className={ui.panel} data-testid="sessions-panel">
      <div className={ui.commandBar}>
        <span className={ui.sectionLabel}>Sessions</span>
        <button
          type="button"
          className={ui.primaryButton}
          onClick={showNewConnection}
          disabled={!online || busy}
        >
          <AddRegular fontSize={14} />
          New connection
        </button>
      </div>
      <div className={ui.paneBody}>
        {notice && (
          <p className={ui.notice} role="alert">
            {notice}
          </p>
        )}
        {sessions.length === 0 ? (
          <p className={ui.emptyState} data-testid="sessions-empty">
            {online
              ? "No active sessions. Click New connection (or press Ctrl+K) to connect to an Azure Dev Box or Direct RDP host."
              : "Daemon offline. Start rdp-use daemon and click Refresh to manage RDP sessions."}
          </p>
        ) : (
          <ul className={styles.list} data-testid="session-list" aria-label="Active sessions">
            {sessions.map((entry) => {
              const focused = entry.targetId === focusedTargetId;
              return (
                <li key={entry.targetId} className={styles.item} data-focused={focused}>
                  <div className={styles.meta}>
                    <strong className={`${styles.name} ${ui.mono}`}>{shortTargetName(entry.targetId)}</strong>
                    <span className={`${styles.uri} ${ui.mono}`}>{entry.targetId}</span>
                    <span className={`${ui.muted} ${ui.tabular}`}>
                      · {entry.user} · gen {entry.generation}
                    </span>
                    {entry.state !== "connected" && (
                      <span
                        className={ui.badge}
                        data-tone={entry.state === "reconnecting" ? "info" : "warn"}
                        title={entry.disconnectReason ?? entry.state}
                      >
                        {entry.state}
                      </span>
                    )}
                    {entry.companionStatus && (
                      <span className={ui.badge} title="Companion DVC status">
                        companion: {entry.companionStatus}
                      </span>
                    )}
                    {entry.recording === "full" && (
                      <span
                        className={ui.badge}
                        data-tone="private"
                        title="Screenshots, typed text, clipboard, commands, and output are kept on this machine"
                      >
                        recording everything
                      </span>
                    )}
                    {entry.humanTakeover && (
                      <span className={ui.badge} data-tone="warn">
                        Takeover
                      </span>
                    )}
                  </div>
                  <div className={styles.actions}>
                    <button
                      type="button"
                      className={ui.quietButton}
                      onClick={() => focusDesktopTab(entry.targetId)}
                    >
                      {focused ? "Focused" : "Open tab"}
                    </button>
                    <button
                      type="button"
                      onClick={() => void close(entry.targetId)}
                      disabled={busy}
                    >
                      Close session
                    </button>
                  </div>
                </li>
              );
            })}
          </ul>
        )}
      </div>
    </div>
  );
}
