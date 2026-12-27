// Single source of truth: all HTTP/WebSocket contract types are generated from
// Rust (`crates/protocol` and `crates/daemon`) into `./generated/` via `just gen-types`.
// Never hand-write duplicate wire structs here.

import type {
  ActionResult,
  ActionStatus,
  AuthLoginRequest,
  AuthLoginResponse,
  AuthLoginScope,
  AvdConnectAuth,
  BatchOutcome,
  CanonicalTarget,
  ClickPoint,
  ClipboardReadResponse,
  ClipboardWriteResponse,
  ConfirmCertificateRequest,
  ConnectProgress,
  ConnectProgressResponse,
  ConnectStage,
  DesktopInputRequest,
  DesktopInputResponse,
  DesktopObserveResponse,
  DevBoxListRequest,
  DevBoxPool,
  DevBoxPowerRequest,
  DevBoxProject,
  DevBoxSummary,
  DevCenterAuthStatus,
  DirectRdpAuth,
  InputAction,
  InputPath,
  MouseButton,
  ObserveRequest,
  OpenSessionRequest as GeneratedOpenSessionRequest,
  PayloadStatus,
  PendingCertificate,
  PowerAction,
  Rect,
  SessionConflict,
  SessionState,
  SessionSummary,
  StreamFrame,
  TargetProvider,
  TrajectoryEvent,
} from "./generated";
import type { VaultStatus } from "./generated";

export type {
  ActionResult,
  ActionStatus,
  AuthLoginRequest,
  AuthLoginResponse,
  AuthLoginScope,
  AvdConnectAuth,
  BatchOutcome,
  CanonicalTarget,
  ClipboardReadResponse,
  ClipboardWriteResponse,
  ConfirmCertificateRequest,
  ConnectProgress,
  ConnectProgressResponse,
  ConnectStage,
  DesktopInputResponse,
  DevBoxListRequest,
  DevBoxPool,
  DevBoxPowerRequest,
  DevBoxProject,
  DevBoxSummary,
  DevCenterAuthStatus,
  InputAction,
  InputPath,
  MouseButton,
  ObserveRequest,
  PayloadStatus,
  PendingCertificate,
  PowerAction,
  Rect,
  SessionConflict,
  SessionState,
  SessionSummary,
  TargetProvider,
  TrajectoryEvent,
};

// Stable Viewer aliases backed directly by generated Rust contract types.
export type DirectAuth = DirectRdpAuth;
export type AuthStatus = VaultStatus;
export type Observation = DesktopObserveResponse;
export type InputRequest = DesktopInputRequest;
export type InputResult = DesktopInputResponse;
export type Click = ClickPoint;
export type Frame = StreamFrame;

// `force` is `#[serde(default)]` in Rust (defaults to false when omitted).
export type OpenSessionRequest = Omit<GeneratedOpenSessionRequest, "force"> & {
  force?: boolean;
};

export interface UiaNode {
  id: number;
  role: string;
  name: string;
  bounds?: Rect | undefined;
}

// Elements of a companion `window_state` snapshot, a flat list in tree order.
interface WindowStateResult {
  uia?: {
    elements?: { index: number; controlType: string; name?: string; bounds?: Rect | null }[];
  };
}

// Companion DVC envelope (`rdp_use_protocol::dvc::DvcResponse`; payload flattened by `status`).
export interface DvcCallResponse<T = Record<string, unknown>> {
  version: number;
  channelEpoch: number;
  requestId: string;
  status: "ok" | "error";
  result?: T;
  code?: string;
  message?: string;
}

export type TerminalHolder = "human" | "agent";

// Result shapes of the companion `terminal_list` / `terminal_read` operations.
export interface TerminalSummary {
  terminalId: string;
  cols: number;
  rows: number;
  holder: TerminalHolder;
  epoch: number;
  closed: boolean;
}

export interface TerminalReadResult {
  terminalId: string;
  cursor: number;
  gap: boolean;
  closed: boolean;
  data: string;
  exitCode?: number | null;
}

export type StreamMessage = TrajectoryEvent | Frame;

export function stepKey(event: TrajectoryEvent): string {
  return `${event.generation}:${event.seq}`;
}

export function eventFrameRef(event: TrajectoryEvent | undefined): string | undefined {
  if (!event) return undefined;
  return event.payloadStatus === "retained" || event.payloadStatus === "unchanged"
    ? event.frameRef
    : undefined;
}

export function eventUiaNodes(event: TrajectoryEvent | undefined): UiaNode[] | undefined {
  if (event?.payloadStatus !== "retained" || event.op !== "window_state") return undefined;
  const { result } = event.response as DvcCallResponse<WindowStateResult>;
  return result?.uia?.elements?.map(({ index, controlType, name, bounds }) => ({
    id: index,
    role: controlType,
    name: name ?? "",
    bounds: bounds ?? undefined,
  }));
}

/** What a full recording kept for this step, apart from its frame. */
export function eventContent(event: TrajectoryEvent | undefined): string | undefined {
  if (event?.payloadStatus !== "retained") return undefined;
  const { actions, clipboardText, request, response } = event;
  if (!actions && clipboardText === undefined && !request) return undefined;
  return JSON.stringify({ actions, clipboardText, request, response }, null, 2);
}

/** Who caused this step. Anything but these two is the daemon itself. */
export function callerName(caller: string): string {
  if (caller === "local-operator") return "Human";
  if (caller === "agent") return "Agent";
  return caller;
}
