import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import type { CSSProperties, KeyboardEvent, PointerEvent } from "react";
import {
  AddRegular,
  ArrowClockwiseRegular,
  DesktopRegular,
  HandLeftFilled,
  HandLeftRegular,
} from "@fluentui/react-icons";
import ui from "../styles/primitives.module.css";
import { eventUiaNodes } from "../types";
import type { Frame, InputAction, MouseButton, TrajectoryEvent, UiaNode } from "../types";
import styles from "./DesktopCanvas.module.css";

export type DesktopGeometry = Pick<Frame, "width" | "height">;

export type DesktopSource =
  | { kind: "live" | "last" | "retained"; frame: Frame }
  | { kind: "onboarding"; online: boolean; onNewConnection: () => void; onRefresh: () => void }
  | { kind: "empty"; message: string };

const frameLabel = {
  retained: "Retained frame",
  live: "Live frame",
  last: "Last frame before disconnect",
  onboarding: "Ready",
  empty: "No frame",
} as const;

const pointerButtons: readonly MouseButton[] = ["left", "middle", "right"];
const modifierKeys = { Shift: true, Control: true, Alt: true, AltGraph: true, Meta: true };
const namedKeys = {
  Escape: true, Backspace: true, Tab: true, Enter: true, Space: true, CapsLock: true,
  Home: true, End: true, PageUp: true, PageDown: true,
  ArrowLeft: true, ArrowRight: true, ArrowUp: true, ArrowDown: true,
  Insert: true, Delete: true, ContextMenu: true, NumLock: true, ScrollLock: true,
  F1: true, F2: true, F3: true, F4: true, F5: true, F6: true,
  F7: true, F8: true, F9: true, F10: true, F11: true, F12: true,
};
const punctuationCodes: Readonly<Record<string, string>> = {
  Minus: "-", Equal: "=", BracketLeft: "[", BracketRight: "]",
  Semicolon: ";", Quote: "'", Backquote: "`", Backslash: "\\",
  Comma: ",", Period: ".", Slash: "/",
};

function physicalKey(code: string): string | undefined {
  if (/^Key[A-Z]$/.test(code)) return code.slice(3).toLowerCase();
  if (/^Digit[0-9]$/.test(code)) return code.slice(5);
  if (Object.hasOwn(namedKeys, code)) return code;
  return Object.hasOwn(punctuationCodes, code) ? punctuationCodes[code] : undefined;
}

const MAX_WHEEL_DELTA = 32767;

/** Window event that `rdp-use-desktop` uses to forward shortcut chords it took from the WebView. */
const SHELL_SHORTCUT_EVENT = "rdp-use-shell-shortcut";

declare global {
  interface Window {
    /** IPC bridge that the `rdp-use-desktop` native shell (wry) injects. Browsers do not have it. */
    ipc?: { postMessage: (message: string) => void };
  }
}

/** Tells the native shell whether the takeover-armed canvas holds keyboard focus. */
function postCanvasFocus(interactive: boolean) {
  window.ipc?.postMessage(JSON.stringify({ type: "canvas_focus", interactive }));
}

function shellShortcutChord(e: Event): string | undefined {
  if (!(e instanceof CustomEvent)) return;
  const detail: unknown = e.detail;
  if (typeof detail !== "object" || detail === null || !("chord" in detail)) return;
  return typeof detail.chord === "string" && detail.chord !== "" ? detail.chord : undefined;
}

interface DesktopCanvasProps {
  source: DesktopSource;
  width: number;
  height: number;
  event: TrajectoryEvent | undefined;
  uiaNode: UiaNode | undefined;
  showUia: boolean;
  onToggleUia: () => void;
  humanTakeover: boolean;
  onToggleTakeover: (() => void) | undefined;
  onSendActions?: ((actions: InputAction[], geometry?: DesktopGeometry) => Promise<void>) | undefined;
  inputError?: string | undefined;
  busy: boolean;
  sessionLabel?: string | undefined;
  sessionState?: "opening" | "connected" | "reconnecting" | "interrupted" | "closed" | undefined;
  disconnectReason?: string | undefined;
  generation?: number | undefined;
  onReconnect?: (() => void) | undefined;
}

export function DesktopCanvas({
  source,
  width,
  height,
  event,
  uiaNode,
  showUia,
  onToggleUia,
  humanTakeover,
  onToggleTakeover,
  onSendActions,
  inputError,
  busy,
  sessionLabel,
  sessionState,
  disconnectReason,
  generation,
  onReconnect,
}: DesktopCanvasProps) {
  const [showClick, setShowClick] = useState(true);
  const [showCrop, setShowCrop] = useState(true);
  const click = showClick ? event?.click : undefined;
  const crop = showCrop ? event?.crop : undefined;
  const uiaNodes = eventUiaNodes(event);
  const uia = showUia && event?.payloadStatus !== "withheld"
    ? uiaNode ? uiaNode.bounds : uiaNodes?.find((node) => node.bounds)?.bounds
    : undefined;
  const dimensions = { aspectRatio: `${width} / ${height}` } as CSSProperties;
  const frame = "frame" in source ? source.frame : undefined;
  const interactive = Boolean(humanTakeover && source.kind === "live" && onSendActions);
  const imgRef = useRef<HTMLImageElement>(null);
  const frameRef = useRef<HTMLDivElement>(null);
  const pointerStart = useRef<{ x: number; y: number; button: MouseButton; pointerId: number } | undefined>(undefined);
  const wheelRemainderRef = useRef({ x: 0, y: 0 });
  const altRightHeld = useRef(false);
  const metaPressedAloneRef = useRef(false);

  const mapPoint = useCallback((clientX: number, clientY: number) => {
    const rect = imgRef.current?.getBoundingClientRect();
    if (!rect || rect.width === 0 || rect.height === 0) return;
    return {
      x: Math.max(0, Math.min(width - 1, Math.floor((clientX - rect.left) * width / rect.width))),
      y: Math.max(0, Math.min(height - 1, Math.floor((clientY - rect.top) * height / rect.height))),
    };
  }, [width, height]);

  useLayoutEffect(() => {
    const element = frameRef.current;
    if (!interactive || !element || !onSendActions) return;

    const onWheel = (e: WheelEvent) => {
      e.preventDefault();
      const point = mapPoint(e.clientX, e.clientY);
      if (!point) return;
      const mode = e.deltaMode;
      const scale = mode === WheelEvent.DOM_DELTA_LINE ? 40 : mode === WheelEvent.DOM_DELTA_PAGE ? 360 : 120 / 100;
      const remainder = wheelRemainderRef.current;
      const x = e.deltaX * scale + remainder.x;
      const y = e.deltaY * scale + remainder.y;
      const ticksX = Math.trunc(x);
      const ticksY = Math.trunc(y);
      remainder.x = x - ticksX;
      remainder.y = y - ticksY;
      const deltaX = Math.max(-MAX_WHEEL_DELTA, Math.min(MAX_WHEEL_DELTA, ticksX));
      const deltaY = Math.max(-MAX_WHEEL_DELTA, Math.min(MAX_WHEEL_DELTA, ticksY));
      if (deltaX === 0 && deltaY === 0) return;
      void onSendActions([{ type: "scroll", ...point, deltaX, deltaY }], { width, height });
    };

    const onShellShortcut = (e: Event) => {
      const chord = shellShortcutChord(e);
      if (!chord || document.activeElement !== element) return;
      metaPressedAloneRef.current = false;
      void onSendActions([{ type: "key", key: chord }]);
    };

    element.addEventListener("wheel", onWheel, { passive: false });
    window.addEventListener(SHELL_SHORTCUT_EVENT, onShellShortcut);
    return () => {
      element.removeEventListener("wheel", onWheel);
      window.removeEventListener(SHELL_SHORTCUT_EVENT, onShellShortcut);
      pointerStart.current = undefined;
      wheelRemainderRef.current.x = 0;
      wheelRemainderRef.current.y = 0;
    };
  }, [height, interactive, mapPoint, onSendActions, width]);

  useEffect(() => {
    const element = frameRef.current;
    if (!interactive || !element || !window.ipc) return;
    const onFocus = () => postCanvasFocus(true);
    const onBlur = () => postCanvasFocus(false);
    postCanvasFocus(document.hasFocus() && document.activeElement === element);
    element.addEventListener("focus", onFocus);
    element.addEventListener("blur", onBlur);
    // Window blur and document teardown must never leave the host keyboard grabbed;
    // the canvas re-reports focus when the window regains it.
    window.addEventListener("blur", onBlur);
    window.addEventListener("pagehide", onBlur);
    return () => {
      element.removeEventListener("focus", onFocus);
      element.removeEventListener("blur", onBlur);
      window.removeEventListener("blur", onBlur);
      window.removeEventListener("pagehide", onBlur);
      postCanvasFocus(false);
    };
  }, [interactive]);

  function onPointerDown(e: PointerEvent<HTMLDivElement>) {
    const button = pointerButtons[e.button];
    if (!button || pointerStart.current) return;
    const point = mapPoint(e.clientX, e.clientY);
    if (!point) return;
    e.preventDefault();
    frameRef.current?.focus({ preventScroll: true });
    e.currentTarget.setPointerCapture(e.pointerId);
    pointerStart.current = { ...point, button, pointerId: e.pointerId };
  }

  function onPointerUp(e: PointerEvent<HTMLDivElement>) {
    const start = pointerStart.current;
    if (start?.pointerId !== e.pointerId) return;
    pointerStart.current = undefined;
    const point = mapPoint(e.clientX, e.clientY);
    if (!point || !onSendActions) return;
    const { x, y } = point;
    const { x: fromX, y: fromY, button } = start;
    if (Math.hypot(x - fromX, y - fromY) >= 4) {
      void onSendActions([{ type: "drag", fromX, fromY, toX: x, toY: y, button }], { width, height });
    } else {
      void onSendActions([{ type: "click", x, y, button }], { width, height });
    }
  }

  function cancelPointer(e: PointerEvent<HTMLDivElement>) {
    if (pointerStart.current?.pointerId === e.pointerId) pointerStart.current = undefined;
  }

  function onKeyDown(e: KeyboardEvent<HTMLDivElement>) {
    if (e.code === "AltRight") altRightHeld.current = true;
    if (!onSendActions) return;
    if (e.key === "Meta") {
      // A Windows-key tap opens the guest Start menu; Meta held for a chord sends that chord instead.
      e.preventDefault();
      if (!e.repeat) metaPressedAloneRef.current = !(e.ctrlKey || e.altKey || e.shiftKey);
      return;
    }
    metaPressedAloneRef.current = false;
    if (Object.hasOwn(modifierKeys, e.key)) return;
    e.preventDefault();
    e.stopPropagation();
    const printable = e.key.length === 1;
    const altGraph = e.getModifierState("AltGraph") || (printable && e.ctrlKey && e.altKey && !e.metaKey &&
      (altRightHeld.current || e.key.charCodeAt(0) > 0x7f));
    if (altGraph) {
      if (printable) void onSendActions([{ type: "type", text: e.key }]);
      return;
    }

    const shift = e.shiftKey ? "Shift+" : "";
    if (e.ctrlKey || e.altKey || e.metaKey) {
      const base = physicalKey(e.code);
      if (!base) return;
      const chord = `${e.ctrlKey ? "Ctrl+" : ""}${e.altKey ? "Alt+" : ""}${e.metaKey ? "Meta+" : ""}${shift}${base}`;
      void onSendActions([{ type: "key", key: chord }]);
    } else {
      const key = e.key === " " ? "Space" : e.key;
      if (Object.hasOwn(namedKeys, key)) {
        void onSendActions([{ type: "key", key: `${shift}${key}` }]);
      } else if (printable) {
        void onSendActions([{ type: "type", text: e.key }]);
      }
    }
  }

  function onKeyUp(e: KeyboardEvent<HTMLDivElement>) {
    if (e.code === "AltRight") altRightHeld.current = false;
    if (e.key !== "Meta" || !metaPressedAloneRef.current) return;
    metaPressedAloneRef.current = false;
    if (!interactive || !onSendActions) return;
    e.preventDefault();
    void onSendActions([{ type: "key", key: "Meta" }]);
  }

  function onFrameBlur() {
    altRightHeld.current = false;
    metaPressedAloneRef.current = false;
  }

  if (source.kind === "onboarding") {
    return (
      <section
        className={`${ui.panel} ${styles.onboardingPanel}`}
        data-testid="desktop-onboarding"
        aria-label="Remote desktop"
      >
        <div className={styles.onboardingCard}>
          <div className={styles.onboardingIcon} aria-hidden="true">
            <DesktopRegular fontSize={20} />
          </div>
          {source.online ? (
            <>
              <h2 className={styles.onboardingTitle}>Connect to a machine</h2>
              <p className={styles.onboardingCopy}>
                Choose an Azure Dev Box or connect directly to a Windows PC. Press Ctrl+K anytime to open connections.
              </p>
              <button
                type="button"
                className={ui.primaryButton}
                onClick={source.onNewConnection}
                disabled={busy}
              >
                <AddRegular fontSize={15} />
                New connection
              </button>
            </>
          ) : (
            <>
              <h2 className={styles.onboardingTitle}>Local daemon is offline</h2>
              <p className={styles.onboardingCopy}>
                Start <code>rdp-use daemon</code> on this host, then refresh to connect.
              </p>
              <button type="button" onClick={source.onRefresh} disabled={busy}>
                <ArrowClockwiseRegular fontSize={15} />
                Refresh
              </button>
            </>
          )}
        </div>
      </section>
    );
  }

  return (
    <section
      className={`${ui.panel} ${styles.desktop}`}
      data-testid="desktop-panel"
      data-takeover={humanTakeover}
      aria-label="Remote desktop"
    >
      {/* Single-row Fluent 2 Calm Command Bar */}
      <div className={styles.commandBar}>
        <div className={styles.identity}>
          <span className={`${styles.sessionTitle} ${ui.mono}`}>{sessionLabel ?? "Desktop"}</span>
          {source.kind !== "empty" && (
            <span className={`${styles.resolution} ${ui.mono}`}>
              {width} × {height}
            </span>
          )}
        </div>
        <div className={styles.controls}>
          <fieldset className={styles.overlayGroup} aria-label="Desktop overlays">
            <button
              type="button"
              className={styles.overlayToggle}
              aria-pressed={showClick}
              onClick={() => setShowClick(!showClick)}
              title="Toggle click marker overlay"
            >
              <span className={styles.overlaySwatch} data-overlay="click" aria-hidden="true" />
              Click
            </button>
            <button
              type="button"
              className={styles.overlayToggle}
              aria-pressed={showUia}
              onClick={onToggleUia}
              title="Toggle UI Automation bounds overlay"
            >
              <span className={styles.overlaySwatch} data-overlay="uia" aria-hidden="true" />
              UIA
            </button>
            <button
              type="button"
              className={styles.overlayToggle}
              aria-pressed={showCrop}
              onClick={() => setShowCrop(!showCrop)}
              title="Toggle delta crop region overlay"
            >
              <span className={styles.overlaySwatch} data-overlay="crop" aria-hidden="true" />
              Crop
            </button>
          </fieldset>
          {onToggleTakeover && (
            <button
              type="button"
              className={styles.takeoverBtn}
              data-armed={humanTakeover}
              data-testid="takeover-toggle"
              onClick={onToggleTakeover}
              disabled={busy}
            >
              {humanTakeover ? <HandLeftFilled fontSize={14} /> : <HandLeftRegular fontSize={14} />}
              {humanTakeover ? "Release takeover" : "Enable takeover"}
            </button>
          )}
        </div>
      </div>

      {sessionState === "reconnecting" && (
        <div className={styles.reconnectingBanner} role="status" aria-live="polite" data-testid="reconnecting-banner">
          <span>
            Reconnecting session (generation {generation ?? "?"})
            {disconnectReason ? ` — ${disconnectReason}` : ""}…
          </span>
          {onReconnect && (
            <button type="button" className={ui.quietButton} onClick={onReconnect} disabled={busy}>
              Open now
            </button>
          )}
        </div>
      )}

      {sessionState === "interrupted" && (
        <div className={styles.interruptedBanner} role="alert" data-testid="interrupted-banner">
          <span>
            Session interrupted (generation {generation ?? "?"})
            {disconnectReason ? `: ${disconnectReason}` : ""}. Reopen to continue.
          </span>
          {onReconnect && (
            <button type="button" className={ui.primaryButton} onClick={onReconnect} disabled={busy}>
              Reconnect
            </button>
          )}
        </div>
      )}

      {inputError && (
        <div className={styles.alertSlot}>
          <p className={ui.notice} data-testid="desktop-input-error" role="alert">
            {inputError}
          </p>
        </div>
      )}

      <figure className={styles.display}>
        <div className={styles.stage}>
          {/* biome-ignore lint/a11y/noStaticElementInteractions: interactive RDP surface forwards raw pointer & keyboard events when Human Takeover is armed */}
          <div
            className={styles.screenFrame}
            data-testid="screen-frame"
            ref={frameRef}
            style={dimensions}
            data-interactive={interactive}
            tabIndex={interactive ? 0 : undefined}
            onContextMenu={interactive ? (e) => e.preventDefault() : undefined}
            onPointerDown={interactive ? onPointerDown : undefined}
            onPointerUp={interactive ? onPointerUp : undefined}
            onPointerCancel={interactive ? cancelPointer : undefined}
            onLostPointerCapture={interactive ? cancelPointer : undefined}
            onKeyDown={interactive ? onKeyDown : undefined}
            onKeyUp={onKeyUp}
            onBlur={onFrameBlur}
          >
            {frame && (
              <img
                ref={imgRef}
                className={styles.screenMedia}
                data-testid="screen-media"
                src={`data:image/png;base64,${frame.pngBase64}`}
                alt="Remote desktop"
                draggable={false}
              />
            )}
            {source.kind === "empty" && <p className={styles.screenMessage}>{source.message}</p>}
            {(click || crop || uia) && (
              <svg className={styles.screenOverlay} viewBox={`0 0 ${width} ${height}`} aria-hidden="true">
                {crop && (
                  <rect
                    className={styles.overlayCrop}
                    x={crop.x}
                    y={crop.y}
                    width={crop.width}
                    height={crop.height}
                  />
                )}
                {uia && (
                  <rect
                    className={styles.overlayUia}
                    x={uia.x}
                    y={uia.y}
                    width={uia.width}
                    height={uia.height}
                  />
                )}
                {click && (
                  <g className={styles.overlayClick} data-blocked={Boolean(click.blocked)}>
                    <circle cx={click.x} cy={click.y} r="11" />
                    <path d={`M ${click.x - 17} ${click.y} h 34 M ${click.x} ${click.y - 17} v 34`} />
                  </g>
                )}
              </svg>
            )}
          </div>
        </div>
        <figcaption className={styles.footer} data-interactive={interactive}>
          <span>
            {interactive
              ? "Human Takeover armed — click desktop to focus keyboard"
              : frameLabel[source.kind]}
          </span>
          {source.kind !== "empty" && (
            <span className={ui.mono}>{width} × {height}</span>
          )}
        </figcaption>
      </figure>
    </section>
  );
}
