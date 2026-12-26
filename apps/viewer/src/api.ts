import type {
  AuthLoginRequest,
  AuthLoginResponse,
  AuthStatus,
  ClipboardReadResponse,
  ClipboardWriteResponse,
  ConnectProgressResponse,
  DevBoxListRequest,
  DevBoxPowerRequest,
  DevBoxSummary,
  DevCenterAuthStatus,
  DvcCallResponse,
  InputRequest,
  InputResult,
  Observation,
  ObserveRequest,
  OpenSessionRequest,
  PortForwardSummary,
  SessionConflict,
  SessionSummary,
  TrajectoryEvent,
  StreamMessage,
} from "./types";

const apiRoot = "/api/v1";
const launchUrl = new URL(window.location.href);
const launchToken = launchUrl.searchParams.get("token");
if (launchUrl.searchParams.has("token")) {
  launchUrl.searchParams.delete("token");
  window.history.replaceState(window.history.state, "", launchUrl);
}

interface ErrorBody {
  code?: string;
  message?: string;
  activeUser?: string;
  activeTargetId?: string;
  generation?: number;
}

export class ApiError extends Error {
  constructor(readonly status: number, readonly detail: ErrorBody | null) {
    super(typeof detail?.message === "string" ? detail.message : `Daemon request failed (${status}).`);
    this.name = "ApiError";
  }

  get conflict(): SessionConflict | undefined {
    const detail = this.detail;
    if (this.status === 409 && detail?.code === "SESSION_CONFLICT" &&
        typeof detail.message === "string" && typeof detail.activeUser === "string" &&
        typeof detail.activeTargetId === "string" && typeof detail.generation === "number") {
      return {
        code: detail.code,
        message: detail.message,
        activeUser: detail.activeUser,
        activeTargetId: detail.activeTargetId,
        generation: detail.generation,
      };
    }
    return undefined;
  }
}

type HttpMethod = "GET" | "POST" | "DELETE";

interface StreamHandlers {
  onOpen: () => void;
  onMessage: (message: StreamMessage) => void;
  onClose: () => void;
}

export class ViewerApi {
  constructor(private readonly token: string) {}

  private async request<T>(
    path: string,
    body?: object,
    signal?: AbortSignal,
    method: HttpMethod = body === undefined ? "GET" : "POST",
  ): Promise<T> {
    const headers = new Headers({ Authorization: `Bearer ${this.token}` });
    const init: RequestInit = {
      method,
      headers,
      credentials: "omit",
      cache: "no-store",
      redirect: "error",
    };
    if (signal) init.signal = signal;
    if (body !== undefined) {
      init.body = JSON.stringify(body);
      headers.set("Content-Type", "application/json");
    }
    const response = await fetch(`${apiRoot}${path}`, init);
    if (!response.ok) {
      const detail = await response.json().catch(() => null) as ErrorBody | null;
      throw new ApiError(response.status, detail);
    }
    return response.json() as Promise<T>;
  }

  listSessions(signal?: AbortSignal) {
    return this.request<{ sessions: SessionSummary[] }>("/sessions", undefined, signal);
  }

  openSession(request: OpenSessionRequest, signal?: AbortSignal) {
    return this.request<SessionSummary>("/sessions/open", request, signal);
  }

  connectProgress(signal?: AbortSignal) {
    return this.request<ConnectProgressResponse>("/sessions/connect-progress", undefined, signal);
  }

  closeSession(targetId: string) {
    return this.request<{ closed: true }>(`${sessionPath(targetId)}/close`, {});
  }

  observe(targetId: string, request: ObserveRequest = {}, signal?: AbortSignal) {
    return this.request<Observation>(`${sessionPath(targetId)}/observe`, request, signal);
  }

  input(targetId: string, request: InputRequest) {
    return this.request<InputResult>(`${sessionPath(targetId)}/input`, request);
  }

  trajectory(targetId: string, signal?: AbortSignal) {
    return this.request<{ events: TrajectoryEvent[] }>(
      `${sessionPath(targetId)}/trajectory`, undefined, signal,
    );
  }

  setTakeover(targetId: string, active: boolean) {
    return this.request<SessionSummary>(`${sessionPath(targetId)}/takeover`, { active });
  }

  dvcCall<T = Record<string, unknown>>(
    targetId: string,
    channel: string,
    op: Record<string, unknown>,
    requestId?: string,
    signal?: AbortSignal,
  ) {
    return this.request<DvcCallResponse<T>>(
      `${sessionPath(targetId)}/dvc`,
      requestId === undefined ? { channel, op } : { channel, op, requestId },
      signal,
    );
  }

  listPortForwards(targetId: string, signal?: AbortSignal) {
    return this.request<{ portForwards: PortForwardSummary[] }>(
      `${sessionPath(targetId)}/tunnels`, undefined, signal,
    );
  }

  openPortForward(targetId: string, remotePort: number, localPort?: number) {
    return this.request<PortForwardSummary>(
      `${sessionPath(targetId)}/tunnels`,
      localPort === undefined ? { remotePort } : { remotePort, localPort },
    );
  }

  closePortForward(targetId: string, tunnelId: string) {
    return this.request<{ closed: boolean }>(
      `${sessionPath(targetId)}/tunnels/${encodeURIComponent(tunnelId)}`,
      undefined,
      undefined,
      "DELETE",
    );
  }

  readClipboard(targetId: string, signal?: AbortSignal) {
    return this.request<ClipboardReadResponse>(`${sessionPath(targetId)}/clipboard`, undefined, signal);
  }

  writeClipboard(targetId: string, text: string) {
    return this.request<ClipboardWriteResponse>(`${sessionPath(targetId)}/clipboard`, { text });
  }

  authStatus(signal?: AbortSignal) {
    return this.request<AuthStatus>("/auth/status", undefined, signal);
  }

  authLogin(request: AuthLoginRequest) {
    return this.request<AuthLoginResponse>("/auth/login", request);
  }

  devBoxAuthStatus(signal?: AbortSignal) {
    return this.request<DevCenterAuthStatus>("/devbox/auth/status", undefined, signal);
  }

  listDevBoxes(filter: DevBoxListRequest = {}, signal?: AbortSignal) {
    return this.request<{ boxes: DevBoxSummary[] }>("/devbox/list", filter, signal);
  }

  powerDevBox(request: DevBoxPowerRequest) {
    return this.request<{ name: string; projectName: string; action: string; httpStatus: number }>(
      "/devbox/power",
      request,
    );
  }

  subscribe(targetId: string, handlers: StreamHandlers): () => void {
    const url = new URL(`${apiRoot}${sessionPath(targetId)}/stream`, window.location.origin);
    url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
    url.searchParams.set("token", this.token);
    const socket = new WebSocket(url);
    socket.onopen = handlers.onOpen;
    socket.onclose = handlers.onClose;
    socket.onmessage = ({ data }) => {
      if (typeof data !== "string") return;
      let message: StreamMessage;
      try {
        message = JSON.parse(data) as StreamMessage;
      } catch {
        return;
      }
      if (message && typeof message === "object" &&
          (("type" in message && message.type === "frame") || "seq" in message)) {
        handlers.onMessage(message);
      }
    };
    return () => {
      socket.onopen = null;
      socket.onclose = null;
      socket.onmessage = null;
      socket.close();
    };
  }
}

function sessionPath(targetId: string): string {
  return `/sessions/${encodeURIComponent(targetId)}`;
}

export async function connectViewer(signal: AbortSignal): Promise<ViewerApi> {
  if (launchToken) return new ViewerApi(launchToken);

  const response = await fetch(`${apiRoot}/bootstrap`, {
    credentials: "omit",
    cache: "no-store",
    redirect: "error",
    signal,
  });
  if (!response.ok) throw new ApiError(response.status, null);
  const bootstrap = await response.json() as { token?: unknown };
  if (typeof bootstrap.token !== "string" || !bootstrap.token) {
    throw new Error("Daemon bootstrap did not supply a token.");
  }
  return new ViewerApi(bootstrap.token);
}
