---
date: 2026-12-11
principles: [clean-extensible-architecture, explicit-authority]
facts: [win32-ordinary-input-secure-desktop, windows-dvc-open-without-admin, freerdp-rdpdr-release-drive-loading, dvc-write-completion-cost]
specs: [session-companion-bootstrap, guest-commands-and-terminals]
---

# companion-bootstrap-over-rdp-drive

**Choice.** Bootstrap and self-update the Windows companion from a dedicated
read-only RDP release drive. Mount it for the life of each supported session
where policy permits. Expose only bundled assets, wait for drive readiness, and
report policy blocks. Stage each install or update, verify its SHA-256 digest
against authenticated release metadata, and activate it in protected Program
Files. Keep the current verified install until the replacement verifies and is
ready to activate. Use DVC for maintenance signaling, not bulk transfer.

Request `HighestAvailable` so an authorized elevated companion can run elevated
commands and interact within the applicable User Interface Privilege Isolation
(UIPI) boundary. This does not grant administrator privileges to standard
users, approve UAC consent, or bypass the secure desktop. If installation or
elevation is unavailable, report it and keep native desktop capability
independent of the companion.

**Cost & rejected.** Depend on permitted drive redirection and authorized
activation. Blob/SAS provisioning adds a remote dependency for already bundled
bytes; bulk DVC adds transfer state and write overhead. Redirecting a broad host
directory or elevating a user-writable install would widen exposure.

**Reopen if.** Policy on a supported target blocks read-only drive redirection,
or an interrupted update can leave the last verified install unusable.

**Unverified.** Demonstrate elevated Program Files installation and automatic
rollback across an interrupted handoff on a live target (read-only drive
mounting, live DVC handshake, bad-digest rejection, and busy refusal have been
verified on a Dev Box).
