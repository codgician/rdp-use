import { useCallback, useEffect, useState } from "react";
import { connectViewer } from "./api";
import type { ViewerApi } from "./api";
import type { InputRequest, InputResult, OpenSessionRequest, SessionSummary } from "./types";

type Connection =
  | { status: "connecting" }
  | { status: "offline" }
  | { status: "online"; api: ViewerApi; sessions: SessionSummary[]; revision: number };

export type SyncTakeover = (targetId: string, generation: number, active: boolean) => void;

export function useWorkspace() {
  const [connection, setConnection] = useState<Connection>({ status: "connecting" });
  const [selectedTarget, selectTarget] = useState("");
  const [revision, setRevision] = useState(0);
  const [refreshing, setRefreshing] = useState(true);
  const [mutating, setMutating] = useState(false);
  const api = connection.status === "online" ? connection.api : undefined;
  const sessions = connection.status === "online" ? connection.sessions : [];
  const session = sessions.find(({ targetId }) => targetId === selectedTarget) ?? sessions[0];

  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;

    async function connect() {
      try {
        const api = await connectViewer(signal);
        const { sessions } = await api.listSessions(signal);
        if (!signal.aborted) setConnection({ status: "online", api, sessions, revision });
      } catch {
        if (!signal.aborted) setConnection({ status: "offline" });
      } finally {
        if (!signal.aborted) setRefreshing(false);
      }
    }

    void connect();
    return () => controller.abort();
  }, [revision]);

  function refresh() {
    setRefreshing(true);
    setRevision((current) => current + 1);
  }

  async function mutate<T>(action: (api: ViewerApi) => Promise<T>): Promise<T> {
    if (connection.status !== "online") throw new Error("The daemon is not reachable.");
    setMutating(true);
    try {
      return await action(connection.api);
    } finally {
      setMutating(false);
    }
  }

  const updateSessions = useCallback(
    (api: ViewerApi, update: (sessions: SessionSummary[]) => SessionSummary[]) => {
      setConnection((current) => current.status === "online" && current.api === api
        ? { ...current, sessions: update(current.sessions) }
        : current);
    },
    [],
  );

  function upsert(api: ViewerApi, session: SessionSummary) {
    updateSessions(api, (current) => current.some(({ targetId }) => targetId === session.targetId)
      ? current.map((entry) => entry.targetId === session.targetId ? session : entry)
      : [...current, session]);
  }

  function openSession(request: OpenSessionRequest, signal?: AbortSignal): Promise<SessionSummary> {
    return mutate(async (api) => {
      const session = await api.openSession(request, signal);
      upsert(api, session);
      selectTarget(session.targetId);
      return session;
    });
  }

  function closeSession(targetId: string) {
    return mutate(async (api) => {
      await api.closeSession(targetId);
      updateSessions(api, (current) => current.filter((entry) => entry.targetId !== targetId));
    });
  }

  function setTakeover(targetId: string, active: boolean) {
    return mutate(async (api) => upsert(api, await api.setTakeover(targetId, active)));
  }

  const syncTakeover = useCallback<SyncTakeover>((targetId, generation, active) => {
    setConnection((current) => {
      if (current.status !== "online") return current;
      const index = current.sessions.findIndex((entry) => entry.targetId === targetId && entry.generation === generation);
      const entry = current.sessions[index];
      if (!entry || entry.humanTakeover === active) return current;
      const sessions = current.sessions.slice();
      sessions[index] = { ...entry, humanTakeover: active };
      return { ...current, sessions };
    });
  }, []);

  const syncSessions = useCallback(async () => {
    if (!api) return;
    try {
      const { sessions: latest } = await api.listSessions();
      updateSessions(api, () => latest);
    } catch {
      // Keep current snapshot until next explicit refresh or lifecycle event.
    }
  }, [api, updateSessions]);

  const sendInput = useCallback(async (targetId: string, request: InputRequest): Promise<InputResult> => {
    if (!api) throw new Error("The daemon is not reachable.");
    return api.input(targetId, request);
  }, [api]);

  return {
    connection,
    session,
    sessions,
    selectTarget,
    refresh,
    busy: refreshing || mutating,
    openSession,
    closeSession,
    setTakeover,
    syncTakeover,
    syncSessions,
    sendInput,
  };
}
