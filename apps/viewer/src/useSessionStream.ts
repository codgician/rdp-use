import { useEffect, useState } from "react";
import type { ViewerApi } from "./api";
import { stepKey } from "./types";
import type { Frame, TrajectoryEvent } from "./types";

const maxRetainedFrames = 8;

type StreamStatus = "connecting" | "live" | "disconnected";

function compareSteps(left: TrajectoryEvent, right: TrajectoryEvent) {
  return left.generation - right.generation || left.seq - right.seq;
}

function mergeSteps(current: TrajectoryEvent[], history: TrajectoryEvent[]) {
  const unique = new Map<string, TrajectoryEvent>();
  for (const event of history) unique.set(stepKey(event), event);
  for (const event of current) unique.set(stepKey(event), event);
  return [...unique.values()].sort(compareSteps);
}

export function useSessionStream(api: ViewerApi | undefined, targetId: string | undefined, generation: number | undefined) {
  const [status, setStatus] = useState<StreamStatus>("connecting");
  const [events, setEvents] = useState<TrajectoryEvent[]>([]);
  const [frame, setFrame] = useState<Frame>();
  const [retained, setRetained] = useState<ReadonlyMap<string, Frame>>(() => new Map());
  const [historyUnavailable, setHistoryUnavailable] = useState(false);
  const [frameUnavailable, setFrameUnavailable] = useState(false);

  useEffect(() => {
    if (api === undefined || targetId === undefined) return;
    const controller = new AbortController();
    const { signal } = controller;
    const approvedRefs = new Set<string>();
    const approvedFrames = new Map<string, Frame>();
    let currentFrame: Frame | undefined;
    let receivedStreamFrame = false;

    function rememberReference(event: TrajectoryEvent) {
      if ((event.payloadStatus === "retained" || event.payloadStatus === "unchanged") && event.frameRef) {
        approvedRefs.add(event.frameRef);
      }
    }

    function displayFrame(next: Frame) {
      if (currentFrame?.observationId === next.observationId) return;
      // Only retain past pixels whose trajectory explicitly references an approved frame.
      if (currentFrame && approvedRefs.has(currentFrame.observationId)) {
        approvedFrames.set(currentFrame.observationId, currentFrame);
        if (approvedFrames.size > maxRetainedFrames) {
          const oldest = approvedFrames.keys().next();
          if (!oldest.done) approvedFrames.delete(oldest.value);
        }
        setRetained(new Map(approvedFrames));
      }
      currentFrame = next;
      setFrame(next);
    }

    const unsubscribe = api.subscribe(targetId, {
      onOpen: () => setStatus("live"),
      onClose: () => setStatus("disconnected"),
      onMessage: (message) => {
        if ("type" in message) {
          receivedStreamFrame = true;
          displayFrame(message);
          return;
        }
        rememberReference(message);
        setEvents((current) => {
          const latest = current.at(-1);
          if (!latest || compareSteps(message, latest) > 0) return [...current, message];
          if (current.some((event) => compareSteps(message, event) === 0)) return current;
          return mergeSteps(current, [message]);
        });
      },
    });

    void api.trajectory(targetId, signal).then(({ events }) => {
      if (signal.aborted) return;
      for (const event of events) rememberReference(event);
      setEvents((current) => mergeSteps(current, events));
    }).catch(() => {
      if (!signal.aborted) setHistoryUnavailable(true);
    });

    void api.observe(targetId, {}, signal).then((observation) => {
      if (signal.aborted || receivedStreamFrame || observation.generation !== generation) return;
      if (observation.crop || !observation.pngBase64) {
        setFrameUnavailable(true);
        return;
      }
      const { observationId, generation: obsGeneration, width, height, pngBase64 } = observation;
      displayFrame({ type: "frame", observationId, generation: obsGeneration, width, height, pngBase64 });
    }).catch(() => {
      if (!signal.aborted && !receivedStreamFrame) setFrameUnavailable(true);
    });

    return () => {
      controller.abort();
      unsubscribe();
    };
  }, [api, generation, targetId]);

  return { status, events, frame, retained, historyUnavailable, frameUnavailable };
}
