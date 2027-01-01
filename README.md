# rdp-use

<img align="right" height="120" width="120" src="assets/logo.png" alt="rdp-use logo">

[![Built with Nix](https://img.shields.io/static/v1?logo=nixos&logoColor=white&label=&message=Built%20with%20Nix&color=41439a)](https://builtwithnix.org)
[![Build & Test](https://github.com/codgician/rdp-use/actions/workflows/ci.yml/badge.svg)](https://github.com/codgician/rdp-use/actions/workflows/ci.yml)
[![Release](https://github.com/codgician/rdp-use/actions/workflows/release.yml/badge.svg)](https://github.com/codgician/rdp-use/actions/workflows/release.yml)
[![Compass](https://github.com/codgician/rdp-use/actions/workflows/compass.yml/badge.svg)](https://github.com/codgician/rdp-use/actions/workflows/compass.yml)

A local-first MCP server, CLI, and live workbench for AI-driven computer use over RDP — supporting both Direct RDP and Azure Virtual Desktop / Microsoft Dev Box.

It supports Linux and Apple Silicon macOS hosts. On macOS, use the Nix package or dev shell: the downloadable release cannot connect yet, and signing in with a security key has not been tried there. Windows builds compile but cannot connect yet.

Each session runs in an isolated FreeRDP 3 worker process with structured guest companion channels, zero-port FIDO2 authentication, and a local recording that keeps metadata only by default.

An agent works on the desktop while a person watches. The person can take over with one click; the agent sees that, and its mouse, keyboard, clipboard, and window actions wait until control is released.

## Quick Start

### 1. Build from source

From the repository root, enter the Nix dev shell (`direnv allow` or `nix develop`) and build the Rust workspace and web viewer:

```bash
nix develop --command bash -c '
  cargo build --workspace
  (cd apps/viewer && npm ci && npm run build)
'
```

### 2. Connect your MCP client

Add `rdp-use mcp` to your MCP client configuration (it automatically starts and connects to the local loopback daemon):

```json
{
  "mcpServers": {
    "rdp-use": {
      "command": "/path/to/rdp-use/target/debug/rdp-use",
      "args": ["mcp"]
    }
  }
}
```

Available MCP tools include `session_open` / `session_list` / `session_close`, `desktop_observe`, `desktop_input`, `guest_info`, `command_run`, `terminal_*`, `file_*`, `recording_*`, `trajectory_list`, and `auth_status`.

To let an agent open a Direct RDP session, put its password in a JSON file that only you can read (mode `0600` on Unix), and name the file in the client configuration above with `"env": { "RDP_USE_RDP_CREDENTIALS_FILE": "/path/to/credentials.json" }`:

```json
[{ "targetId": "direct-rdp://host:3389", "user": "alice", "password": "…" }]
```

The agent opens the session with `targetId` and `user` and never sees the password. If the desktop asks for another one after connecting, as the GNOME login screen does, add it to the entry under a name, such as `"secrets": { "login": "…" }`; the agent types it by that name. A daemon that is already running keeps the file it was started with.

The first time a machine presents a self-signed certificate, confirm it in the viewer or with `rdp-use trust direct-rdp://host:3389`, then open the session again. If you know its SHA-256 fingerprint, you can add it to the entry as `tlsFingerprint` instead. An operator can also enter a password directly in the workbench for a manual connection.

### 3. Open the Live Workbench

Run the local daemon directly to serve the Dockview + Fluent 2 web workbench on loopback (`http://127.0.0.1:7312` by default):

```bash
./target/debug/rdp-use daemon
```

Add `--recording full` to also keep screenshots, typed text, clipboard, commands, and their output on this machine, for example to find out why a run failed. It can capture passwords typed into the remote desktop. The `just` commands in this repository turn it on.

### 4. Authenticate for AVD / Dev Box (optional)

For Azure Virtual Desktop / Microsoft Dev Box targets, sign in once with your operator identity in the embedded sign-in window (or import a refresh token):

```bash
# FIDO2 sign-in in the embedded window; opens no browser and no local port
./target/debug/rdp-use auth login --tenant <TENANT_ID> --login-hint you@example.com

# Check vault status
./target/debug/rdp-use auth status
```

## Architecture & Compass

Project goals, principles, verified facts, architectural decisions, and specs are maintained in `docs/` with [Compass](https://github.com/codgician/compass). Start with [Goals](docs/goals.md).

In the dev shell:

- `.agents/skills/compass/scripts/compass check` validates all records in the working tree.
- `.agents/skills/compass/scripts/compass diff` summarizes record changes for review.

## License

[MIT](LICENSE). This is an independent project, not affiliated with or endorsed by Microsoft.
