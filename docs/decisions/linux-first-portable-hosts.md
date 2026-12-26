---
date: 2026-12-26
principles: [clean-extensible-architecture, explicit-authority]
supersedes: [cross-platform-host-portability]
---

# linux-first-portable-hosts

**Choice.** Support Linux hosts now. Keep the daemon, protocol, viewer, worker,
and desktop shell compiling on Windows and macOS, and make both work before the
first release.

Choose approaches that exist on all three systems: WinPR primitives instead of
POSIX-only APIs in `freerdp_shim.c`, the system WebView in the desktop shell, and
credential storage and sign-in hooks behind narrow platform seams. Keep core
crates free of unguarded OS-specific imports.

**Cost & rejected.** Problems on Windows and macOS stay hidden for longer. CI
builds the worker there without FreeRDP, so it cannot connect, and credential
files get no protection of their own on Windows. Promising all three systems now
would claim something nobody has run. Designing for Linux alone would be simpler,
but POSIX assumptions spread quickly and are expensive to remove later.

**Reopen if.** Something the host must do has no workable equivalent on Windows
or macOS.
