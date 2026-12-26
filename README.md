# rdp-use

<img align="right" height="120" width="120" src="assets/logo.png" alt="rdp-use logo">

[![Built with Nix](https://img.shields.io/static/v1?logo=nixos&logoColor=white&label=&message=Built%20with%20Nix&color=41439a)](https://builtwithnix.org)
[![Build & Test](https://github.com/codgician/rdp-use/actions/workflows/ci.yml/badge.svg)](https://github.com/codgician/rdp-use/actions/workflows/ci.yml)
[![Release](https://github.com/codgician/rdp-use/actions/workflows/release.yml/badge.svg)](https://github.com/codgician/rdp-use/actions/workflows/release.yml)
[![Compass](https://github.com/codgician/rdp-use/actions/workflows/compass.yml/badge.svg)](https://github.com/codgician/rdp-use/actions/workflows/compass.yml)

A local-first, cross-platform MCP server, CLI, and live workbench for AI-driven computer use over RDP — supporting both Direct RDP and Azure Virtual Desktop / Microsoft Dev Box.

Each session runs in an isolated FreeRDP 3 worker process with structured guest companion channels (`RdpUse.{Control,Maintenance,Tunnel}.v1`), zero-port FIDO2 authentication, and metadata-only trajectory auditing by default.

Built for safe human-in-the-loop oversight with side-by-side live desktop viewing, action step inspection, single-user session conflict fencing, and one-click operator takeover.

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

Available MCP tools include `session_open` / `session_list` / `session_close`, `desktop_observe`, `desktop_input`, `guest_info`, `command_run`, `terminal_*`, `file_*`, `port_forward_*`, `trajectory_list`, and `auth_status`.

### 3. Open the Live Workbench

Run the local daemon directly to serve the Dockview + Fluent 2 web workbench on loopback (`http://127.0.0.1:7312` by default):

```bash
./target/debug/rdp-use daemon
```

### 4. Authenticate for AVD / Dev Box (optional)

For Azure Virtual Desktop / Microsoft Dev Box targets, sign in once with your operator identity over the zero-port browser pipe (or import a refresh token):

```bash
# Zero-port FIDO2 sign-in (Linux Edge over anonymous FD 3/4 pipe)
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
