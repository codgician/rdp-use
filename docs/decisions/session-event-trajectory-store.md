---
date: 2026-12-11
principles: [evidence-driven-evolution, privacy-by-omission]
specs: [trajectory-event-store, viewer-live-and-replay, evaluation-guest-readback]
---

# session-event-trajectory-store

**Choice.** Use one session-scoped, append-only Session Event & Trajectory Store.
Record ordered action admissions and results, timing, and, where policy permits,
before/after frame references, filtered UI Automation snapshots, and terminal
I/O. Retain approved payloads once; distinguish unchanged, missing, and withheld
content. Live access does not permit retention or export. For future port
forwards, record open and close events only; never inspect or record payloads.

Live Viewer tails the stream. Trajectory Replay seeks events without reissuing
input. Evaluation batch-runs named scenarios, asserts outcomes with independent
guest readback, and diffs comparable events across runs.

**Cost & rejected.** Maintain a common event schema, seekable history, and
explicit retention rules. Separate viewer, replay, and evaluation pipelines
would reconstruct different histories. Video alone cannot establish outcomes,
and retaining raw frames and transcripts indiscriminately would expose
sensitive content.

**Unverified.** How much disk space a full recording takes, and whether it needs
a limit.
