import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { DockviewReact } from "dockview-react";
import type { DockviewApi, DockviewReadyEvent, IDockviewPanelProps } from "dockview-react";
import {
  AddRegular,
  ArrowClockwiseRegular,
  ArrowResetRegular,
  DesktopRegular,
  HandLeftFilled,
  WeatherMoonRegular,
  WeatherSunnyRegular,
} from "@fluentui/react-icons";
import { ApiError } from "./api";
import styles from "./App.module.css";
import { DesktopCanvas } from "./components/DesktopCanvas";
import ui from "./styles/primitives.module.css";
import type { DesktopGeometry, DesktopSource } from "./components/DesktopCanvas";
import { NewConnectionDialog } from "./components/NewConnectionDialog";
import { PortForwardsPanel } from "./components/PortForwardsPanel";
import { SessionsPanel } from "./components/SessionsPanel";
import { StepInspector } from "./components/StepInspector";
import { TerminalsPanel } from "./components/TerminalsPanel";
import { WorkbenchTab } from "./components/WorkbenchTab";
import { eventFrameRef, stepKey } from "./types";
import type { DesktopInputResponse, InputAction, InputRequest, TrajectoryEvent, UiaNode } from "./types";
import { useSessionStream } from "./useSessionStream";
import { useTheme } from "./useTheme";
import { useWorkspace } from "./useWorkspace";
import type { SyncTakeover } from "./useWorkspace";
import {
  WorkbenchContext,
  defaultInspectState,
  shortTargetName,
  useWorkbench,
} from "./WorkbenchContext";
import type { SessionInspectState, SessionStreamSnapshot } from "./WorkbenchContext";

const LAYOUT_STORAGE_KEY = "rdp-use.dockview.layout.v2";
const EMPTY_DESKTOP_PANEL_ID = "desktop:empty";
const DEFAULT_GEOMETRY = { width: 1280, height: 720 };

function desktopPanelId(targetId: string): string {
  return `desktop:${targetId}`;
}

type DesktopPanelProps = IDockviewPanelProps<{ targetId?: string }>;

function DesktopPanelView({ params, syncTakeover, syncSessions }: DesktopPanelProps & {
  syncTakeover: SyncTakeover;
  syncSessions: () => Promise<void>;
}) {
  const targetId = params?.targetId ?? "";
  const {
    api,
    online,
    busy,
    sessions,
    inspectByTarget,
    reportStream,
    setInspectState,
    showNewConnection,
    sendInput,
    toggleTakeover,
    takeoverError,
  } = useWorkbench();

  const session = targetId ? sessions.find((s) => s.targetId === targetId) : undefined;
  const generation = session?.generation;
  const stream = useSessionStream(api, session?.targetId, generation);
  const latestFrameRef = useRef(stream.frame);
  const [inputError, setInputError] = useState("");
  const inputQueueRef = useRef<{ pending?: Promise<void> } | undefined>(undefined);

  useLayoutEffect(() => {
    latestFrameRef.current = stream.frame;
  }, [stream.frame]);

  useEffect(() => {
    if (!session) return;
    reportStream(session.targetId, {
      status: stream.status,
      frame: stream.frame,
      events: stream.events,
      historyUnavailable: stream.historyUnavailable,
    });
  }, [session, stream.status, stream.frame, stream.events, stream.historyUnavailable, reportStream]);

  const inspectState = (targetId ? inspectByTarget[targetId] : undefined) ?? defaultInspectState;
  const events = stream.events;
  const latestLifecycleKey = useMemo(() => {
    for (let index = events.length - 1; index >= 0; index--) {
      const event = events[index];
      if (!event || event.targetId !== targetId) continue;
      if (event.op === "connection_state" || event.op === "connection_open") {
        return `${event.generation}:${event.seq}:${event.outcome}`;
      }
    }
    return undefined;
  }, [events, targetId]);

  const syncedLifecycleRef = useRef<string | undefined>(undefined);
  useEffect(() => {
    if (!latestLifecycleKey || syncedLifecycleRef.current === latestLifecycleKey) return;
    syncedLifecycleRef.current = latestLifecycleKey;
    void syncSessions();
  }, [latestLifecycleKey, syncSessions]);

  useEffect(() => {
    if (session?.state !== "reconnecting") return;
    const timer = window.setInterval(() => {
      void syncSessions();
    }, 1000);
    return () => window.clearInterval(timer);
  }, [session?.state, syncSessions]);

  const { latestTakeover, lastReleaseSeq } = useMemo(() => {
    let latestTakeover: TrajectoryEvent | undefined;
    let lastReleaseSeq: number | undefined;
    for (let index = events.length - 1; index >= 0; index--) {
      const event = events[index];
      if (event?.op !== "human_takeover" || event.targetId !== targetId || event.generation !== generation) continue;
      if (event.outcome === "released") {
        latestTakeover ??= event;
        lastReleaseSeq = event.seq;
        break;
      }
      if (event.outcome === "active") latestTakeover ??= event;
    }
    return { latestTakeover, lastReleaseSeq };
  }, [events, generation, targetId]);
  const followLive = inspectState.inspectedKey === undefined;
  const step = followLive
    ? events.at(-1)
    : events.find((event) => stepKey(event) === inspectState.inspectedKey);
  const overlayStep = followLive && session && step?.generation !== session.generation ? undefined : step;
  const uiaNode = overlayStep && inspectState.highlight?.key === stepKey(overlayStep)
    ? inspectState.highlight.node
    : undefined;

  let source: DesktopSource;
  if (!session && !targetId) {
    source = {
      kind: "onboarding",
      online,
      onNewConnection: showNewConnection,
      onRefresh: () => window.location.reload(),
    };
  } else if (!session) {
    source = {
      kind: "empty",
      message: !online
        ? "Daemon is offline. Start rdp-use daemon and click Refresh."
        : "This session is no longer active.",
    };
  } else if (!followLive) {
    if (eventFrameRef(step)) {
      source = { kind: "empty", message: "Retained frame preview is not loaded in this view." };
    } else if (step?.payloadStatus === "withheld") {
      source = { kind: "empty", message: "Frame withheld by metadata-only trajectory policy." };
    } else {
      source = { kind: "empty", message: "No frame recorded for this step." };
    }
  } else if (stream.frame?.generation === session.generation) {
    source = { kind: stream.status === "disconnected" ? "last" : "live", frame: stream.frame };
  } else {
    source = {
      kind: "empty",
      message: stream.status === "disconnected"
        ? "Stream disconnected before a frame arrived."
        : "Waiting for live desktop frame...",
    };
  }

  const humanTakeover = latestTakeover ? latestTakeover.outcome === "active" : session?.humanTakeover === true;
  const interactive = humanTakeover && source.kind === "live";
  // A release invalidates queued input even if a subsequent activation arrived in the same render.
  // biome-ignore lint/correctness/useExhaustiveDependencies: intentional cache invalidation on session/takeover release boundary
  const queue = useMemo<{ pending?: Promise<void> } | undefined>(
    () => (interactive ? {} : undefined),
    [api, interactive, targetId, generation, lastReleaseSeq],
  );

  useLayoutEffect(() => {
    inputQueueRef.current = queue;
    setInputError("");
    return () => { inputQueueRef.current = undefined; };
  }, [queue]);

  useLayoutEffect(() => {
    if (latestTakeover && session?.humanTakeover !== humanTakeover) {
      syncTakeover(targetId, latestTakeover.generation, humanTakeover);
    }
  }, [humanTakeover, latestTakeover, session?.humanTakeover, syncTakeover, targetId]);

  const onSendActions = useCallback((actions: InputAction[], geometry?: DesktopGeometry): Promise<void> => {
    if (!queue || inputQueueRef.current !== queue || !api || generation === undefined) return Promise.resolve();
    if (!geometry && actions.some(({ type }) =>
      type === "click" || type === "double_click" || type === "drag" || type === "scroll"
    )) return Promise.resolve();

    function matchesGeometry(frame: DesktopGeometry) {
      if (!geometry || (frame.width === geometry.width && frame.height === geometry.height)) return true;
      setInputError("Desktop resized; pointer action skipped");
      return false;
    }

    const send = async () => {
      if (inputQueueRef.current !== queue) return;
      const frame = latestFrameRef.current;
      if (frame?.generation !== generation || !matchesGeometry(frame)) return;
      const { observationId } = frame;
      const request: InputRequest = { observationId, generation, actions };
      try {
        let result: DesktopInputResponse;
        try {
          result = await sendInput(targetId, request);
        } catch (error) {
          if (!(error instanceof ApiError) || error.detail?.code !== "STALE_OBSERVATION") throw error;
          if (inputQueueRef.current !== queue) return;
          const latest = latestFrameRef.current;
          if (latest?.generation !== generation || !matchesGeometry(latest)) return;
          const baseline = latest.observationId === observationId
            ? await api.observe(targetId, { generation })
            : latest;
          if (inputQueueRef.current !== queue) return;
          const current = latestFrameRef.current;
          if (baseline.generation !== generation || current?.generation !== generation) return;
          if (!matchesGeometry(baseline) || !matchesGeometry(current)) return;
          if (baseline.observationId === observationId) throw error;
          result = await sendInput(targetId, { ...request, observationId: baseline.observationId });
        }
        if (inputQueueRef.current !== queue) return;
        if (result.outcome === "completed") {
          setInputError("");
        } else if (result.outcome === "unknown") {
          setInputError("Desktop input delivery could not be confirmed.");
        } else {
          setInputError(result.results.find(({ status }) => status === "failed")?.message || "Could not send desktop input.");
        }
      } catch (error) {
        if (inputQueueRef.current === queue) {
          setInputError(error instanceof Error ? error.message : "Could not send desktop input.");
        }
      }
    };

    // Preserve gesture and keystroke order even if requests take different amounts of time.
    queue.pending = queue.pending ? queue.pending.then(send) : send();
    return queue.pending;
  }, [api, generation, queue, sendInput, targetId]);

  const width = ("frame" in source ? source.frame.width : session?.width) || DEFAULT_GEOMETRY.width;
  const height = ("frame" in source ? source.frame.height : session?.height) || DEFAULT_GEOMETRY.height;

  const onToggleUia = useCallback(() => {
    if (!targetId) return;
    setInspectState(targetId, (prev) => ({ ...prev, showUia: !prev.showUia }));
  }, [setInspectState, targetId]);

  return (
    <div className={styles.desktopHost}>
      {takeoverError && <p className={ui.notice} role="alert">{takeoverError}</p>}
      <DesktopCanvas
        source={source}
        width={width}
        height={height}
        event={overlayStep}
        uiaNode={uiaNode}
        showUia={inspectState.showUia}
        onToggleUia={onToggleUia}
        humanTakeover={humanTakeover}
        onToggleTakeover={session ? () => void toggleTakeover(session.targetId) : undefined}
        onSendActions={interactive ? onSendActions : undefined}
        inputError={interactive ? inputError : undefined}
        busy={busy}
        sessionLabel={session ? `${shortTargetName(session.targetId)} · ${session.user}` : undefined}
        sessionState={session?.state}
        disconnectReason={session?.disconnectReason}
        generation={session?.generation}
        onReconnect={
          session?.state === "interrupted" || session?.state === "reconnecting"
            ? showNewConnection
            : undefined
        }
      />
    </div>
  );
}

function TrajectoryPanelView() {
  const {
    focusedTargetId,
    focusedSession,
    streams,
    inspectByTarget,
    setInspectState,
  } = useWorkbench();

  const effectiveTarget = focusedSession ? focusedTargetId : "";
  const stream = effectiveTarget ? streams[effectiveTarget] : undefined;
  const inspectState = (effectiveTarget ? inspectByTarget[effectiveTarget] : undefined) ?? defaultInspectState;
  const events = stream?.events ?? [];
  const followLive = inspectState.inspectedKey === undefined;
  const step = followLive
    ? events.at(-1)
    : events.find((event) => stepKey(event) === inspectState.inspectedKey);
  const overlayStep = followLive && focusedSession && step?.generation !== focusedSession.generation
    ? undefined
    : step;
  const uiaNode = overlayStep && inspectState.highlight?.key === stepKey(overlayStep)
    ? inspectState.highlight.node
    : undefined;

  const status = !focusedSession
    ? "Idle"
    : stream?.status === "live"
      ? "Live"
      : stream?.status === "disconnected"
        ? "Disconnected"
        : "Connecting";

  const onInspect = useCallback((event: TrajectoryEvent) => {
    if (!effectiveTarget) return;
    setInspectState(effectiveTarget, (prev) => ({
      ...prev,
      inspectedKey: stepKey(event),
      highlight: undefined,
    }));
  }, [effectiveTarget, setInspectState]);

  const onFollowLive = useCallback(() => {
    if (!effectiveTarget) return;
    setInspectState(effectiveTarget, (prev) => ({
      ...prev,
      inspectedKey: undefined,
      highlight: undefined,
    }));
  }, [effectiveTarget, setInspectState]);

  const onSelectNode = useCallback((node: UiaNode) => {
    if (!effectiveTarget || !step) return;
    setInspectState(effectiveTarget, (prev) => ({
      ...prev,
      showUia: true,
      highlight: { key: stepKey(step), node },
    }));
  }, [effectiveTarget, setInspectState, step]);

  return (
    <StepInspector
      events={events}
      step={step}
      uiaNode={uiaNode}
      followLive={followLive}
      onFollowLive={onFollowLive}
      onInspect={onInspect}
      onSelectNode={onSelectNode}
      status={status}
      historyUnavailable={Boolean(stream?.historyUnavailable)}
      sessionLabel={focusedSession ? shortTargetName(focusedSession.targetId) : undefined}
    />
  );
}

const dockComponents = {
  trajectory: TrajectoryPanelView,
  terminals: TerminalsPanel,
  forwards: PortForwardsPanel,
  sessions: SessionsPanel,
};

function buildDefaultLayout(api: DockviewApi, targetIds: string[]) {
  api.clear();
  const primaryTarget = targetIds[0];
  const firstPanel = primaryTarget
    ? api.addPanel({
        id: desktopPanelId(primaryTarget),
        component: "desktop",
        tabComponent: "fluent",
        title: `Desktop · ${shortTargetName(primaryTarget)}`,
        params: {
          icon: "desktop",
          targetId: primaryTarget,
          closable: true,
        },
      })
    : api.addPanel({
        id: EMPTY_DESKTOP_PANEL_ID,
        component: "desktop",
        tabComponent: "fluent",
        title: "Desktop",
        params: {
          icon: "desktop",
          closable: false,
        },
      });

  for (const extraTarget of targetIds.slice(1)) {
    api.addPanel({
      id: desktopPanelId(extraTarget),
      component: "desktop",
      tabComponent: "fluent",
      title: `Desktop · ${shortTargetName(extraTarget)}`,
      params: {
        icon: "desktop",
        targetId: extraTarget,
        closable: true,
      },
      position: { referencePanel: firstPanel, direction: "within" },
    });
  }

  api.addPanel({
    id: "trajectory",
    component: "trajectory",
    tabComponent: "fluent",
    title: "Live Trajectory",
    params: { icon: "trajectory", closable: false },
    position: { referencePanel: firstPanel, direction: "right" },
    initialWidth: 360,
  });

  const sessionsPanel = api.addPanel({
    id: "sessions",
    component: "sessions",
    tabComponent: "fluent",
    title: "Sessions",
    params: { icon: "sessions", closable: false },
    position: { referencePanel: firstPanel, direction: "below" },
    initialHeight: 195,
  });

  api.addPanel({
    id: "terminals",
    component: "terminals",
    tabComponent: "fluent",
    title: "Terminals",
    params: { icon: "terminals", closable: false },
    position: { referencePanel: sessionsPanel, direction: "within" },
  });

  api.addPanel({
    id: "forwards",
    component: "forwards",
    tabComponent: "fluent",
    title: "Port Forwards",
    params: { icon: "forwards", closable: false },
    position: { referencePanel: sessionsPanel, direction: "within" },
  });

  firstPanel.api.setActive();
}

export default function App() {
  const workspace = useWorkspace();
  const { connection, sessions, syncTakeover, syncSessions } = workspace;
  const components = useMemo(() => ({
    ...dockComponents,
    desktop: (props: DesktopPanelProps) => (
      <DesktopPanelView {...props} syncTakeover={syncTakeover} syncSessions={syncSessions} />
    ),
  }), [syncSessions, syncTakeover]);
  const { preference, resolved, cycleTheme } = useTheme();
  const [takeoverError, setTakeoverError] = useState("");
  const [newConnectionOpen, setNewConnectionOpen] = useState(false);
  const [focusedTargetId, setFocusedTargetId] = useState("");
  const [streams, setStreams] = useState<Record<string, SessionStreamSnapshot>>({});
  const [inspectByTarget, setInspectByTarget] = useState<Record<string, SessionInspectState>>({});
  const dockApiRef = useRef<DockviewApi | null>(null);

  const showNewConnection = useCallback(() => setNewConnectionOpen(true), []);
  const closeNewConnection = useCallback(() => setNewConnectionOpen(false), []);

  // Global Ctrl+K / Cmd+K quick-connect shortcut (paused when Human Takeover canvas is focused).
  useEffect(() => {
    const onGlobalKey = (e: KeyboardEvent) => {
      if (!(e.ctrlKey || e.metaKey) || e.altKey || e.shiftKey || e.key.toLowerCase() !== "k") {
        return;
      }
      const active = document.activeElement;
      if (active instanceof HTMLElement && active.dataset.interactive === "true") {
        return;
      }
      e.preventDefault();
      setNewConnectionOpen(true);
    };
    window.addEventListener("keydown", onGlobalKey);
    return () => window.removeEventListener("keydown", onGlobalKey);
  }, []);

  const online = connection.status === "online";
  const focusedSession = useMemo(
    () => sessions.find((s) => s.targetId === focusedTargetId) ?? sessions[0],
    [sessions, focusedTargetId],
  );
  const takeoverSessions = useMemo(() => sessions.filter((s) => s.humanTakeover), [sessions]);

  const reportStream = useCallback((targetId: string, snapshot: SessionStreamSnapshot) => {
    setStreams((prev) => ({ ...prev, [targetId]: snapshot }));
  }, []);

  const setInspectState = useCallback(
    (targetId: string, updater: (prev: SessionInspectState) => SessionInspectState) => {
      setInspectByTarget((prev) => ({
        ...prev,
        [targetId]: updater(prev[targetId] ?? defaultInspectState),
      }));
    },
    [],
  );

  const focusDesktopTab = useCallback((targetId: string) => {
    setFocusedTargetId(targetId);
    const api = dockApiRef.current;
    if (!api) return;
    const id = desktopPanelId(targetId);
    const existing = api.getPanel(id);
    if (existing) {
      existing.api.setActive();
      return;
    }
    const existingDesktop = api.panels.find((p) => p.id.startsWith("desktop:"));
    const panel = api.addPanel({
      id,
      component: "desktop",
      tabComponent: "fluent",
      title: `Desktop · ${shortTargetName(targetId)}`,
      params: { icon: "desktop", targetId, closable: true },
      ...(existingDesktop
        ? { position: { referencePanel: existingDesktop, direction: "within" as const } }
        : {}),
    });
    panel.api.setActive();
  }, []);

  // Sync live daemon sessions into Dockview Desktop tabs
  useEffect(() => {
    const api = dockApiRef.current;
    if (!api) return;
    if (sessions.length === 0) {
      if (!api.getPanel(EMPTY_DESKTOP_PANEL_ID)) {
        const ref = api.panels.find((p) => p.id.startsWith("desktop:"));
        const emptyPanel = api.addPanel({
          id: EMPTY_DESKTOP_PANEL_ID,
          component: "desktop",
          tabComponent: "fluent",
          title: "Desktop",
          params: { icon: "desktop", closable: false },
          ...(ref ? { position: { referencePanel: ref, direction: "within" as const } } : {}),
        });
        emptyPanel.api.setActive();
      }
      setFocusedTargetId("");
      return;
    }
    const emptyPanel = api.getPanel(EMPTY_DESKTOP_PANEL_ID);
    for (const entry of sessions) {
      const id = desktopPanelId(entry.targetId);
      if (!api.getPanel(id)) {
        const ref = api.panels.find((p) => p.id.startsWith("desktop:")) ?? emptyPanel;
        api.addPanel({
          id,
          component: "desktop",
          tabComponent: "fluent",
          title: `Desktop · ${shortTargetName(entry.targetId)}`,
          params: { icon: "desktop", targetId: entry.targetId, closable: true },
          ...(ref ? { position: { referencePanel: ref, direction: "within" as const } } : {}),
        });
      }
    }
    if (emptyPanel) emptyPanel.api.close();

    if (!sessions.some((s) => s.targetId === focusedTargetId)) {
      const first = sessions[0];
      if (first) focusDesktopTab(first.targetId);
    }
  }, [sessions, focusedTargetId, focusDesktopTab]);

  const toggleTakeover = useCallback(async (targetId: string) => {
    const target = sessions.find((s) => s.targetId === targetId);
    if (!target) return;
    setTakeoverError("");
    try {
      await workspace.setTakeover(target.targetId, !target.humanTakeover);
    } catch (error) {
      setTakeoverError(error instanceof Error ? error.message : "Could not update human takeover.");
    }
  }, [sessions, workspace]);

  const handleOpenSession = useCallback(async (request: Parameters<typeof workspace.openSession>[0]) => {
    const opened = await workspace.openSession(request);
    focusDesktopTab(opened.targetId);
    return opened;
  }, [workspace, focusDesktopTab]);

  const handleCloseSession = useCallback(async (targetId: string) => {
    await workspace.closeSession(targetId);
    const panel = dockApiRef.current?.getPanel(desktopPanelId(targetId));
    if (panel) panel.api.close();
  }, [workspace]);

  const onReady = useCallback((event: DockviewReadyEvent) => {
    const api = event.api;
    dockApiRef.current = api;

    let restored = false;
    try {
      const saved = window.localStorage.getItem(LAYOUT_STORAGE_KEY);
      if (saved) {
        api.fromJSON(JSON.parse(saved));
        restored = api.panels.length > 0;
      }
    } catch {
      restored = false;
    }

    if (!restored) {
      buildDefaultLayout(api, sessions.map((s) => s.targetId));
    }
    api.onDidActivePanelChange((event) => {
      const panelId = event?.panel?.id;
      if (panelId === EMPTY_DESKTOP_PANEL_ID) {
        setFocusedTargetId("");
      } else if (panelId?.startsWith("desktop:")) {
        setFocusedTargetId(panelId.slice("desktop:".length));
      }
    });
    api.onDidLayoutChange(() => {
      try {
        window.localStorage.setItem(LAYOUT_STORAGE_KEY, JSON.stringify(api.toJSON()));
      } catch {
        // Ignore quota/storage errors.
      }
    });
  }, [sessions]);

  const resetLayout = useCallback(() => {
    const api = dockApiRef.current;
    if (!api) return;
    try {
      window.localStorage.removeItem(LAYOUT_STORAGE_KEY);
    } catch {
      // Ignore storage errors.
    }
    buildDefaultLayout(api, sessions.map((s) => s.targetId));
  }, [sessions]);

  const contextValue = useMemo(() => ({
    api: connection.status === "online" ? connection.api : undefined,
    online,
    busy: workspace.busy,
    sessions,
    focusedTargetId,
    focusedSession,
    streams,
    inspectByTarget,
    reportStream,
    setInspectState,
    focusDesktopTab,
    showNewConnection,
    openSession: handleOpenSession,
    closeSession: handleCloseSession,
    sendInput: workspace.sendInput,
    toggleTakeover,
    takeoverError,
  }), [
    connection,
    online,
    workspace.busy,
    sessions,
    focusedTargetId,
    focusedSession,
    streams,
    inspectByTarget,
    reportStream,
    setInspectState,
    focusDesktopTab,
    showNewConnection,
    handleOpenSession,
    handleCloseSession,
    workspace.sendInput,
    toggleTakeover,
    takeoverError,
  ]);

  const themeLabel = preference === "system"
    ? `Auto (${resolved === "dark" ? "Dark" : "Light"})`
    : preference === "dark"
      ? "Dark"
      : "Light";

  return (
    <WorkbenchContext.Provider value={contextValue}>
      <div className={styles.shell}>
        <header className={styles.topbar}>
          <div className={styles.brand}>
            <img className={styles.brandMark} src="/favicon.svg" alt="" aria-hidden="true" />
            <span className={styles.brandTitle}>rdp-use</span>
            <span
              className={ui.badge}
              data-tone={online ? "ok" : connection.status === "connecting" ? "warn" : "neutral"}
            >
              <span className={ui.statusDot} aria-hidden="true" />
              {online ? "Online" : connection.status === "connecting" ? "Connecting" : "Offline"}
            </span>
          </div>

          <div className={styles.toolbar}>
            {takeoverSessions.length > 0 && takeoverSessions[0] && (
              <button
                type="button"
                className={styles.takeoverPill}
                onClick={() => {
                  const first = takeoverSessions[0];
                  if (first) focusDesktopTab(first.targetId);
                }}
                title="Focus session with Human Takeover armed"
              >
                <HandLeftFilled fontSize={14} />
                {takeoverSessions.length === 1
                  ? `Takeover: ${shortTargetName(takeoverSessions[0].targetId)}`
                  : `${takeoverSessions.length} takeovers active`}
              </button>
            )}

            {sessions.length > 0 && (
              <label className={styles.targetSelect}>
                <DesktopRegular fontSize={14} aria-hidden="true" />
                <select
                  aria-label="Focus session tab"
                  value={focusedSession?.targetId ?? ""}
                  onChange={(e) => focusDesktopTab(e.target.value)}
                >
                  {sessions.map((entry) => (
                    <option key={entry.targetId} value={entry.targetId}>
                      {shortTargetName(entry.targetId)} · {entry.user}{entry.humanTakeover ? " [Takeover]" : ""}
                    </option>
                  ))}
                </select>
              </label>
            )}

            <button
              type="button"
              className={ui.primaryButton}
              onClick={showNewConnection}
              disabled={!online || workspace.busy}
              title="Open New Connection dialog (Ctrl+K)"
            >
              <AddRegular fontSize={14} />
              Connect
            </button>

            <span className={styles.divider} aria-hidden="true" />

            <button
              type="button"
              className={ui.quietButton}
              onClick={workspace.refresh}
              disabled={workspace.busy}
              title="Refresh sessions"
              aria-label="Refresh sessions"
            >
              <ArrowClockwiseRegular fontSize={15} />
            </button>

            <button
              type="button"
              className={ui.quietButton}
              onClick={resetLayout}
              title="Reset layout"
              aria-label="Reset layout"
            >
              <ArrowResetRegular fontSize={15} />
            </button>

            <button
              type="button"
              className={ui.quietButton}
              onClick={cycleTheme}
              title={`Theme: ${themeLabel} (click to cycle)`}
              aria-label={`Theme: ${themeLabel}`}
            >
              {resolved === "dark" ? <WeatherMoonRegular fontSize={15} /> : <WeatherSunnyRegular fontSize={15} />}
            </button>
          </div>
        </header>

        <main className={styles.workbenchHost}>
          <DockviewReact
            className="dockview-theme-fluent"
            components={components}
            tabComponents={{ fluent: WorkbenchTab }}
            onReady={onReady}
          />
        </main>
        <NewConnectionDialog open={newConnectionOpen} onClose={closeNewConnection} />
      </div>
    </WorkbenchContext.Provider>
  );
}
