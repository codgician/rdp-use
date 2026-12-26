---
date: 2026-12-26
principles: [evidence-driven-evolution, privacy-by-omission]
specs: [trajectory-event-store]
depends: [session-event-trajectory-store]
---

# configurable-recording-detail

**Choice.** Let the operator set how much a recording keeps. The default keeps
metadata only. While we develop `rdp-use`, the repository's own commands turn on
full recording: frames, UI snapshots, typed text, clipboard, commands, and
terminal output. That gives us the evidence to debug failures, and lets agents
improve `rdp-use` from their own runs.

Recordings stay on this machine. No setting records sign-in credentials, tokens,
or traffic through a forwarded port.

**Cost & rejected.** A full recording takes disk space and contains whatever was
on the screen or typed, which can include a password typed into the guest.
Recording everything by default would do that to people who never chose it.
Keeping metadata only during development leaves too little to explain a failure.

**Reopen if.** Recordings need to leave the machine they were made on.

**Unverified.** How much disk space full recording uses, and whether it needs a
limit.
