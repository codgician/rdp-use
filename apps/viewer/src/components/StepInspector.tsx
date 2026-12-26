import { memo, useEffect, useRef, useState } from "react";
import { CheckmarkRegular, CopyRegular } from "@fluentui/react-icons";
import ui from "../styles/primitives.module.css";
import { callerName, eventContent, eventFrameRef, eventUiaNodes, stepKey } from "../types";
import type { TrajectoryEvent, UiaNode } from "../types";
import styles from "./StepInspector.module.css";

interface StepInspectorProps {
  events: TrajectoryEvent[];
  step: TrajectoryEvent | undefined;
  uiaNode: UiaNode | undefined;
  followLive: boolean;
  onFollowLive: () => void;
  onInspect: (event: TrajectoryEvent) => void;
  onSelectNode: (node: UiaNode) => void;
  status: "Live" | "Connecting" | "Disconnected" | "Idle";
  historyUnavailable: boolean;
  sessionLabel?: string | undefined;
}

const timeFormat = new Intl.DateTimeFormat(undefined, { timeStyle: "medium" });

function outcomeTone(outcome: string): "ok" | "warn" | "error" {
  const lower = outcome.toLowerCase();
  if (lower.includes("error") || lower.includes("fail") || lower.includes("reject") || lower.includes("deny")) {
    return "error";
  }
  if (["block", "refused", "warn", "interrupt", "cancel"].some((word) => lower.includes(word))) {
    return "warn";
  }
  return "ok";
}

function CopyableId({ value, label }: { value: string; label: string }) {
  const [copied, setCopied] = useState(false);

  useEffect(() => {
    if (!copied) return;
    const timer = window.setTimeout(() => setCopied(false), 1600);
    return () => window.clearTimeout(timer);
  }, [copied]);

  async function handleCopy() {
    try {
      await navigator.clipboard.writeText(value);
      setCopied(true);
    } catch {
      // Clipboard may be unavailable in restricted contexts.
    }
  }

  return (
    <span className={styles.copyRow}>
      <span className={`${styles.copyText} ${ui.mono}`} title={value}>
        {value}
      </span>
      <button
        type="button"
        className={styles.copyBtn}
        onClick={() => void handleCopy()}
        aria-label={`Copy ${label}`}
        title={copied ? "Copied" : `Copy ${label}`}
      >
        {copied ? <CheckmarkRegular fontSize={13} /> : <CopyRegular fontSize={13} />}
      </button>
    </span>
  );
}

export const StepInspector = memo(function StepInspector({
  events,
  step,
  uiaNode,
  followLive,
  onFollowLive,
  onInspect,
  onSelectNode,
  status,
  historyUnavailable,
  sessionLabel,
}: StepInspectorProps) {
  const timeline = useRef<HTMLOListElement>(null);

  // biome-ignore lint/correctness/useExhaustiveDependencies: re-scroll to bottom whenever a new step appends while following live
  useEffect(() => {
    const list = timeline.current;
    if (followLive && list) list.scrollTop = list.scrollHeight;
  }, [events.length, followLive]);

  const selectedKey = step && stepKey(step);
  const frameRef = eventFrameRef(step);
  const uiaNodes = eventUiaNodes(step);
  const content = eventContent(step);
  const statusTone = status === "Live" ? "ok" : status === "Disconnected" ? "warn" : "neutral";
  const stepTone = step ? outcomeTone(step.outcome) : "ok";

  return (
    <aside className={`${ui.panel} ${styles.inspector}`} aria-label="Live Trajectory">
      <div className={ui.commandBar}>
        <div className={ui.commandGroup}>
          <span className={ui.sectionLabel}>Trajectory</span>
          {sessionLabel && <span className={`${ui.badge} ${ui.mono}`}>{sessionLabel}</span>}
        </div>
        <span className={ui.badge} data-tone={statusTone}>
          <span className={ui.statusDot} aria-hidden="true" />
          {status}
        </span>
      </div>

      <div className={styles.modeBar} data-inspecting={!followLive}>
        <span>{followLive ? "Following latest step" : "Inspecting historical step"}</span>
        <button
          type="button"
          className={ui.quietButton}
          aria-pressed={followLive}
          onClick={onFollowLive}
          disabled={followLive}
        >
          Follow Live
        </button>
      </div>

      <div className={styles.timelineSection}>
        {historyUnavailable && (
          <p className={ui.notice} data-tone="warn" role="status">
            Earlier trajectory steps could not be loaded.
          </p>
        )}
        {events.length === 0 ? (
          <p className={ui.emptyState}>No steps recorded yet.</p>
        ) : (
          <ol className={styles.timeline} ref={timeline} data-testid="trajectory-list" aria-label="Trajectory steps">
            {events.map((event) => {
              const key = stepKey(event);
              const tone = outcomeTone(event.outcome);
              return (
                <li key={key}>
                  <button
                    type="button"
                    className={styles.stepRow}
                    aria-pressed={key === selectedKey}
                    onClick={() => onInspect(event)}
                  >
                    <span className={`${styles.stepSeq} ${ui.mono}`}>#{event.seq}</span>
                    <span className={styles.outcomeDot} data-tone={tone} aria-hidden="true" />
                    <span className={styles.stepMain}>
                      <span className={styles.stepOp} data-testid="trajectory-op">
                        {event.op.replaceAll("_", " ")}
                      </span>
                      <span className={styles.stepSummary}>
                        {callerName(event.caller)}{event.summary && ` · ${event.summary}`}
                      </span>
                    </span>
                    <span className={`${styles.stepDuration} ${ui.mono}`}>{event.durationMs} ms</span>
                  </button>
                </li>
              );
            })}
          </ol>
        )}
      </div>

      <section className={styles.detailPane} data-testid="step-detail" aria-label="Selected step details">
        {step ? (
          <>
            {/* 1. Primary focal point: Outcome + Operation + Timing strip */}
            <section className={styles.detailHeader} aria-label="Step summary">
              <div className={styles.detailHeaderTop}>
                <h3 className={styles.detailTitle}>
                  <span>{step.op.replaceAll("_", " ")}</span>
                  <span className={`${ui.badge} ${ui.mono}`}>#{step.seq}</span>
                </h3>
                <span className={ui.badge} data-tone={stepTone}>
                  <span className={ui.statusDot} aria-hidden="true" />
                  {step.outcome}
                </span>
              </div>
              {step.summary && <p className={styles.detailSummary}>{step.summary}</p>}
              <div className={`${styles.detailStats} ${ui.tabular}`}>
                <span>{timeFormat.format(step.timestampMs)}</span>
                <span className={ui.mono}>{step.durationMs} ms</span>
                <span
                  className={ui.badge}
                  data-tone={step.payloadStatus === "withheld" ? "private" : "neutral"}
                >
                  {step.payloadStatus.replaceAll("_", " ")}
                </span>
              </div>
            </section>

            {/* 2. Contextual action payload (shown only when relevant) */}
            {(step.click || step.crop) && (
              <section className={styles.contextCard} aria-label="Action payload">
                <span className={ui.sectionLabel}>Action context</span>
                <dl className={styles.kvGrid}>
                  {step.click && (
                    <>
                      <dt className={styles.kvTerm}>Click</dt>
                      <dd className={`${styles.kvValue} ${ui.mono}`}>
                        ({step.click.x}, {step.click.y}) · {step.click.path}
                        {step.click.blocked ? " · blocked" : ""}
                      </dd>
                    </>
                  )}
                  {step.crop && (
                    <>
                      <dt className={styles.kvTerm}>Delta crop</dt>
                      <dd className={`${styles.kvValue} ${ui.mono}`}>
                        {step.crop.width} × {step.crop.height} at ({step.crop.x}, {step.crop.y})
                      </dd>
                    </>
                  )}
                </dl>
              </section>
            )}

            {/* 3. Core operational metadata */}
            <section className={styles.contextCard} aria-label="Execution context">
              <span className={ui.sectionLabel}>Context</span>
              <dl className={styles.kvGrid}>
                <dt className={styles.kvTerm}>Caller</dt>
                <dd className={styles.kvValue}>{callerName(step.caller)}</dd>
                <dt className={styles.kvTerm}>Generation</dt>
                <dd className={`${styles.kvValue} ${ui.mono}`}>gen {step.generation}</dd>
                <dt className={styles.kvTerm}>Operation</dt>
                <dd className={`${styles.kvValue} ${ui.mono}`}>{step.op}</dd>
              </dl>
            </section>

            {/* 4. UI Automation snapshot (progressive disclosure when present) */}
            <section className={styles.contextCard} aria-label="UI Automation">
              <span className={ui.sectionLabel}>UI Automation</span>
              {step.payloadStatus === "withheld" ? (
                <p className={ui.muted}>Not kept: this recording keeps metadata only.</p>
              ) : uiaNodes?.length ? (
                <>
                  <p className={ui.muted}>Select an element to highlight its recorded bounds on the desktop.</p>
                  <UiaTree nodes={uiaNodes} selectedId={uiaNode?.id} onSelect={onSelectNode} />
                  {uiaNode && !uiaNode.bounds && (
                    <p className={ui.muted}>No bounds were recorded for this element.</p>
                  )}
                </>
              ) : (
                <p className={ui.muted}>No UIA snapshot recorded for this step.</p>
              )}
            </section>

            {/* 5. Typed text, clipboard, commands, and output kept by a full recording */}
            {content && (
              <details className={styles.disclosure}>
                <summary className={styles.disclosureSummary}>Recorded content</summary>
                <pre className={`${styles.recorded} ${ui.mono}`} data-testid="recorded-content">{content}</pre>
              </details>
            )}

            {/* 6. Progressive disclosure for raw technical identifiers */}
            <details className={styles.disclosure}>
              <summary className={styles.disclosureSummary}>Technical identifiers</summary>
              <div className={styles.disclosureBody}>
                <dl className={styles.kvGrid}>
                  <dt className={styles.kvTerm}>Target ID</dt>
                  <dd className={styles.kvValue}>
                    <CopyableId value={step.targetId} label="target ID" />
                  </dd>
                  {step.requestId && (
                    <>
                      <dt className={styles.kvTerm}>Request ID</dt>
                      <dd className={styles.kvValue}>
                        <CopyableId value={step.requestId} label="request ID" />
                      </dd>
                    </>
                  )}
                  {frameRef && (
                    <>
                      <dt className={styles.kvTerm}>Frame ref</dt>
                      <dd className={styles.kvValue}>
                        <CopyableId value={frameRef} label="frame reference" />
                      </dd>
                    </>
                  )}
                </dl>
              </div>
            </details>
          </>
        ) : (
          <p className={ui.emptyState}>Select a step from the trajectory to inspect its outcome and metadata.</p>
        )}
      </section>
    </aside>
  );
});

interface UiaTreeProps {
  nodes: UiaNode[];
  selectedId: number | undefined;
  onSelect: (node: UiaNode) => void;
}

function UiaTree({ nodes, selectedId, onSelect }: UiaTreeProps) {
  return (
    <ul className={styles.uiaTree} aria-label="UI Automation elements">
      {nodes.map((node) => (
        <li key={node.id}>
          <button
            type="button"
            className={styles.uiaNodeBtn}
            aria-pressed={node.id === selectedId}
            onClick={() => onSelect(node)}
          >
            <span className={`${styles.uiaRole} ${ui.mono}`}>{node.role}</span>
            <span className={styles.uiaName}>{node.name || "Unnamed element"}</span>
          </button>
        </li>
      ))}
    </ul>
  );
}
