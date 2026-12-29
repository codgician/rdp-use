# nixpkgs

## nixpkgs-freerdp-darwin-shadow-server

The locked nixpkgs cannot build FreeRDP's shadow server on macOS. FreeRDP builds
there with the package's own `buildServer = false` option.

- Context: 2026-12-27; nixpkgs `cdaea047fcab`, FreeRDP 3.34.2, Apple SDK 14.4, `aarch64-darwin`.
- Evidence: `server/shadow/Mac/mac_clipboard.m` failed to compile because `NSPasteboard.accessBehavior` is missing from that SDK. The unpatched source built without the servers.
- Probe: `nix build --inputs-from . nixpkgs#freerdp`
