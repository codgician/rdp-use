# Goals & Roadmap

Goals evolve by milestone and carry no Compass IDs. Exactly one slice is marked
`Active` at a time; advancing `Active` to the next slice requires owner approval
after its exit criteria are demonstrated. Keep completed slices brief (or remove
them once superseded) so this file stays one page; Git retains prior milestones.

## Active — Slice 1: Local Core & Viewer Alignment

Establish the Rust core workspace, FreeRDP 3 isolated worker for `direct-rdp`,
core desktop observation/input, basic append-only trajectory storage, and align
the Viewer UX via breadboarding and multi-variant prototypes.

**Exit criteria:**
- [ ] `direct-rdp` connects to a real Windows target with TLS verification/pinning and runs `desktop_observe` (full, crop, delta) and `desktop_input` (`session-discovery-and-auth`, `session-connection-lifecycle`, `desktop-observe-and-input`).
- [x] CI contract beacons verify worker crash isolation, no input replay on disconnect, single-active-user conflict/`force` handling, and metadata-only default trajectory logging (`session-transport-isolation`, `trajectory-event-store`).
- [ ] One real session's trajectory is persisted and inspectable in the initial Web Viewer SPA (`viewer-live-and-replay`).
- [x] Viewer information architecture and layout direction are approved by the owner.

## Next — Slice 2: AVD Dev Box & Full Phase 1

Cover the full Dev Box workflow on top of the same core: `avd-devbox`
discovery/lifecycle (`project_list`, `box_list`, `box_create`, `box_power`) and
embedded FIDO2 auth, always-mounted read-only companion bootstrap
and verified self-update, read-only UIA, clipboard, commands, ConPTY terminals,
files, and loopback-only CDP port forwarding.

**Exit criteria:**
- [x] Interactive physical YubiKey FIDO2 sign-in and guest FIDO2 PRT rollover are verified live on an Entra-joined Dev Box (`embedded-fido2-auth-no-external-browser`).
- [ ] Companion bootstrap, SHA-256 self-update/rollback, `window_state`, `command_run`, `terminal_*`, `file_*`, and loopback `port_forward_*` pass contract beacons and live verification (`session-companion-bootstrap`, `desktop-windows-uia-and-clipboard`, `guest-commands-and-terminals`, `guest-files-and-loopback-forwarding`).
- [ ] Live Viewer supports live desktop, interactive terminals, and trajectory timeline replay (`viewer-live-and-replay`).

## Later — Slice 3: Evaluation & Optional Desktop Shell

Add the repeatable Evaluation runner with independent guest readback and cross-run
diffs, plus the optional thin Electron shell for in-process FIDO2 sign-in and full
RDP keyboard shortcut passthrough.

**Exit criteria:**
- [ ] Named evaluation scenarios execute over the production MCP/HTTP surface, assert outcomes via independent guest readback, and produce comparable run diffs (`evaluation-guest-readback`).
- [ ] Optional Electron shell hosts the same SPA with in-process FIDO2 redirect capture and full RDP shortcut passthrough while headless CLI operation stays unchanged (`desktop-shell-ergonomics`).

## Horizon (Not Scheduled)

- Additional transport backends behind the transport seam: local KVM, Hyper-V, or VNC.
## Host portability

- Keep the core daemon, protocol, viewer, and FreeRDP 3 worker portable across Windows, macOS, and Linux hosts (`docs/decisions/cross-platform-host-portability.md`).

## Out of scope for now

- A hosted multi-tenant intermediary
- Remote MicroVM credential handoff
- Non-Windows guest companions
