set shell := ["bash", "-euo", "pipefail", "-c"]

# Development runs keep everything, so that a failure can be explained and agents can improve
# rdp-use from their own runs.
export RDP_USE_RECORDING := env("RDP_USE_RECORDING", "full")

# Regenerate Viewer TypeScript contracts from Rust types (single source of truth).
gen-types:
    cargo test -p rdp-use-daemon export_ts_bindings -- --ignored --nocapture

# Regenerate Fluent 2 DTCG tokens and CSS Module TypeScript declarations.
gen-design:
    npm --prefix apps/viewer run gen:tokens
    npm --prefix apps/viewer run gen:css-types

# Build both the Web Viewer SPA and all Rust binaries.
build: viewer
    cargo build --bins

# Run real headless browser E2E smoke test against built Viewer + daemon.
e2e: build
    node tests/e2e/viewer_smoke.mjs

# Build the Web Viewer static assets (apps/viewer/dist).
viewer:
    @if [ ! -d apps/viewer/node_modules ]; then npm --prefix apps/viewer ci; fi
    npm --prefix apps/viewer run build

# Start the local daemon with FreeRDP worker and built Viewer assets.
daemon listen="127.0.0.1:7312": build
    ./target/debug/rdp-use daemon \
      --listen {{listen}} \
      --worker-bin ./target/debug/rdp-worker \
      --worker-backend freerdp \
      --viewer-dir apps/viewer/dist

# Launch the embedded desktop Viewer shell.
desktop: build
    ./target/debug/rdp-use-desktop viewer

# Interactive FIDO2 sign-in via the embedded desktop shell.
login tenant login_hint="": build
    @if [ -n "{{login_hint}}" ]; then \
      ./target/debug/rdp-use auth login --tenant "{{tenant}}" --login-hint "{{login_hint}}"; \
    else \
      ./target/debug/rdp-use auth login --tenant "{{tenant}}"; \
    fi

# Run all Rust workspace tests.
test:
    cargo test --workspace

# Run static checks across Rust, generated TS/token/CSS-Module contracts, Viewer lint & typecheck, and Compass.
check: gen-types gen-design
    git diff --exit-code apps/viewer/src/generated apps/viewer/src
    cargo check --workspace
    npm --prefix apps/viewer run lint
    npm --prefix apps/viewer run typecheck
    .agents/skills/compass/scripts/compass check
