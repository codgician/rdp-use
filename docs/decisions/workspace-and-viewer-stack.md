---
date: 2026-12-12
principles: [clean-extensible-architecture]
specs: [viewer-live-and-replay, viewer-design-system, viewer-declarative-quality-gates, session-transport-isolation]
depends: [rust-core-web-viewer-optional-shell]
---

# workspace-and-viewer-stack

**Choice.** Organize the repository as a Rust Cargo workspace (`crates/protocol`, `crates/daemon`, `crates/rdp-worker`) alongside `apps/viewer` (React + TypeScript + Vite static SPA built into static assets served by the Rust daemon) and `tests/beacons/` (CODEOWNERS-protected deterministic contract beacons). Keep viewer UI components loosely coupled behind W3C DTCG semantic design tokens (`apps/viewer/design-tokens.json` → `src/generated/tokens.css`), typed CSS Modules (`*.module.css`), declarative lint gates (Stylelint + Biome + rendered `axe-core`/layout E2E assertions), and `ts-rs`-generated daemon contracts so layout shells can evolve without drift or visual regressions.

**Cost & rejected.** Introduces a Node/Vite build step alongside Cargo. Rejected server-side frameworks (such as Next.js) because the daemon embeds static SPA assets with zero runtime Node dependency; rejected vanilla DOM to keep complex synchronized state (canvas overlays, step inspector, and terminal drawer) maintainable.

**Reopen if.** React reconciliation overhead degrades live framebuffer or high-rate trajectory responsiveness even with isolated canvas rendering, or the static bundle size becomes a material distribution burden.
