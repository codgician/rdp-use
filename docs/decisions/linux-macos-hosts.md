---
date: 2026-12-27
principles: [clean-extensible-architecture, explicit-authority]
facts: [nixpkgs-freerdp-darwin-shadow-server, macos-first-launch-assessment, macos-wkwebview-webauthn-entitlement]
depends: [freerdp-worker-isolation, embedded-fido2-auth-no-external-browser]
supersedes: [linux-first-portable-hosts]
---

# linux-macos-hosts

**Choice.** Support Linux and Apple Silicon macOS hosts now, on macOS through the
Nix package and dev shell. A defect on either system counts equally, and CI
builds and tests the Nix package, with FreeRDP, on both. Keep the daemon,
protocol, viewer, worker, and desktop shell compiling on Windows, and make them
work there before the first release.

Choose approaches that exist on all three systems: WinPR primitives instead of
POSIX-only APIs in `freerdp_shim.c`, the system WebView in the desktop shell, and
credential storage and sign-in hooks behind narrow platform seams. Keep core
crates free of unguarded OS-specific imports.

**Cost & rejected.** Every change now has two systems to hold up on, and macOS CI
runs are slower. The downloadable macOS worker is built without FreeRDP and
cannot connect until release packages bundle it, so macOS users need Nix until
then. Problems on Windows stay hidden for longer, and credential files get no
protection of their own there. Staying Linux-first would cost less, but it let
macOS break without anyone noticing. Promising Windows too would claim something
nobody has run.

**Reopen if.** Something the host must do has no workable equivalent on macOS or
Windows, or the locked nixpkgs can no longer build FreeRDP on macOS.

**Unverified.** On macOS, sign-in with a physical security key, and a session with
a real Windows machine or Dev Box. Only an IronRDP test server has been used.
