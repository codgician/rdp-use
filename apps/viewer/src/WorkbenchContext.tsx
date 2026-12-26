import { createContext, useContext } from "react";
import type { ViewerApi } from "./api";
import type { Frame, InputRequest, InputResult, OpenSessionRequest, SessionSummary, TrajectoryEvent, UiaNode } from "./types";

export interface SessionStreamSnapshot {
  status: "idle" | "connecting" | "live" | "disconnected";
  frame: Frame | undefined;
  events: TrajectoryEvent[];
  historyUnavailable: boolean;
}

export interface SessionInspectState {
  inspectedKey?: string | undefined;
  highlight?: { key: string; node: UiaNode } | undefined;
  showUia: boolean;
}

export interface WorkbenchContextValue {
  api: ViewerApi | undefined;
  online: boolean;
  busy: boolean;
  sessions: SessionSummary[];
  focusedTargetId: string;
  focusedSession: SessionSummary | undefined;
  streams: Record<string, SessionStreamSnapshot>;
  inspectByTarget: Record<string, SessionInspectState>;
  reportStream: (targetId: string, snapshot: SessionStreamSnapshot) => void;
  setInspectState: (targetId: string, updater: (prev: SessionInspectState) => SessionInspectState) => void;
  focusDesktopTab: (targetId: string) => void;
  showNewConnection: () => void;
  openSession: (request: OpenSessionRequest, signal?: AbortSignal) => Promise<SessionSummary>;
  closeSession: (targetId: string) => Promise<void>;
  sendInput: (targetId: string, request: InputRequest) => Promise<InputResult>;
  toggleTakeover: (targetId: string) => Promise<void>;
  takeoverError: string;
}

export const defaultInspectState: SessionInspectState = { showUia: true };

export const WorkbenchContext = createContext<WorkbenchContextValue | null>(null);

export function useWorkbench(): WorkbenchContextValue {
  const value = useContext(WorkbenchContext);
  if (!value) throw new Error("useWorkbench must be used inside WorkbenchContext.Provider");
  return value;
}

export function shortTargetName(targetId: string): string {
  const withoutScheme = targetId.replace(/^[a-z0-9+-]+:\/\//i, "");
  const segments = withoutScheme.split("/").filter(Boolean);
  return segments.at(-1) ?? targetId;
}
