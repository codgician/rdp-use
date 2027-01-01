---
date: 2026-12-11
principles: [ground-truth-fidelity, explicit-authority, evidence-driven-evolution]
facts: [win32-ordinary-input-secure-desktop]
specs: [desktop-observe-and-input, desktop-windows-uia-and-clipboard, guest-files]
depends: [session-event-trajectory-store]
---

# desktop-observation-primitives

**Choice.** Make `desktop_observe` full-frame by default, with opt-in local crop,
delta from a caller-owned observation, and bounded settle, which waits until
nothing is painted any more: an idle desktop repaints nothing. Bind baselines to
the session generation and frame geometry; report stale baselines and unchanged
frames explicitly. Preserve normal remote layout and visual effects. Route all
physical pointer and keyboard input exclusively through the transport's native
input path (FreeRDP client input for Phase 1; future VNC/KVM native input behind
the same transport boundary). Do not implement a second `SendInput` path inside
the Windows companion; instead, focus the companion on closing the gaps native
transport input cannot cover—read-only desktop/focus/UIA sensing, foreground
window verification, and headless structured execution (ConPTY terminals,
commands, files, and loopback forwarding). Keep physical RDP input separate from
read-only, filtered UI Automation (UIA) snapshots; a snapshot neither delivers
input nor grants invocation authority. Defer semantic executors, OCR,
set-of-mark overlays (SoM), and QuickJS until matched live evaluations with
independent guest readback show repeatable failures the primitives cannot
address.

For headed guest Edge, allow explicitly session-authorized Chrome DevTools
Protocol (CDP) access to a dedicated guest browser profile via a DVC port
forward. Bind both endpoints to loopback and tear down the forward on session
loss. As specified by [session-event-trajectory-store](session-event-trajectory-store.md),
record only open and close events; never inspect or retain tunnel payloads.

**Cost & rejected.** Track baselines and supervise a session-bound tunnel.
Separate crop, delta, and settle tools would fragment observation. Implementing
a second guest-side `SendInput` path in the companion was rejected: it would
duplicate coordinate/key mapping, tie basic input to Windows guests, complicate
path-switching semantics, and still leave secure-desktop / UIPI limits
(`win32-ordinary-input-secure-desktop`). Transport-native input remains
fire-and-forget and subject to guest focus/IME state, so callers rely on
re-observation and companion sensing rather than synthetic delivery ACKs, and
UAC consent remains guarded by explicit operator authority rather than a
companion input gate. Remote resize and reduced effects change what the operator
or agent sees: a resize makes the open windows reflow, which took about 0.7 s to
settle. The observed default EGFX path did not expose the instrumented GDI text
orders. Headless guest Edge did not sign in under the tested policy;
non-loopback CDP or a browser extension would expand access without a
demonstrated need.

**Reopen if.** Matched live evaluations show repeatable task failures that
physical input and pixel or UIA observation cannot address.

**Unverified.** Port forwarding is not offered yet: the guest side exists, but
nothing listens on the host. Once it does, demonstrate loopback isolation,
session teardown, and guest readback on the live path before relying on it.
