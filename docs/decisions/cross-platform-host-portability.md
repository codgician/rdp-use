---
date: 2026-12-12
principles: [clean-extensible-architecture, explicit-authority]
---

# cross-platform-host-portability

**Choice.** Keep the core daemon, protocol, viewer, and FreeRDP 3 worker portable across Windows, macOS, and Linux hosts from the start. Use WinPR primitives instead of POSIX-only APIs in `freerdp_shim.c`, keep OS-specific credential storage and broker hooks behind narrow platform seams, and keep core crates free of unguarded OS-specific imports.

**Cost & rejected.** Adds minor abstraction cost for credential storage (Unix `0600` files vs macOS Keychain / Windows DPAPI) and non-Nix CI/build configuration for FreeRDP 3 on Windows and macOS. Rejects locking the worker and core to Linux-only POSIX APIs and postponing portability until after parity, because POSIX assumptions spread quickly into C shims and path/permission handling.

**Reopen if.** A mandatory core host capability becomes permanently single-OS with no viable equivalent on the other two desktop platforms.
