---
date: 2026-12-11
principles: [clean-extensible-architecture, explicit-authority]
facts: [freerdp-native-aad-connection, freerdp-3-34-aad-jwk-thumbprint-order, nixpkgs-freerdp-darwin-shadow-server, freerdp-client-context-handlers]
specs: [session-connection-lifecycle, session-transport-isolation]
---

# freerdp-worker-isolation

**Choice.** Run FreeRDP 3.34.2 or later within major version 3, which carries
both the GHSA-hxr8-g765-5ww6 and the RFC 7638 JWK thumbprint order fixes, in an
isolated subprocess with private IPC. Give the worker only what it needs to
connect; keep the refresh token and private PoP key in the daemon. A worker
crash ends the affected session, not the daemon or vault. Report the
interruption without replaying input.

Nix builds take FreeRDP's source unmodified from the locked nixpkgs. On macOS
they leave out its servers, which the worker does not use, through the package's
own option. Do not package or pin a separate version here; update it with
`nix flake update`.

Separate Target Providers (`direct-rdp` for host:port CredSSP/NLA or `.rdp`
files, and `avd-devbox` for Dev Center discovery plus AVD ARM `.rdpw` and Entra
FIDO2 PoP) from the shared FreeRDP 3 transport interface, so standard RDP and
Dev Box reuse identical session semantics, DVCs, companion, viewer, and
trajectory behavior, and future local KVM, Hyper-V, or VNC backends can plug in
later without redesign. Do not implement non-RDP backends now.

**Cost & rejected.** A new FreeRDP release arrives only once nixpkgs has it.
Supervise a subprocess and maintain an IPC boundary. Loading
FreeRDP in the daemon would expose the API process to native failures; delegating
transport to a web client would tie execution to that client. Reusing FreeRDP
avoids writing another RDP stack.

**Reopen if.** A worker crash affects the daemon or another session, or measured
IPC overhead prevents meeting a desktop input or observation latency requirement.

**Unverified.** Validate native launch, uncached guest authentication, input, and
crash containment with the packaged worker in a live session.
