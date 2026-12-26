## viewer-design-system

The Web Viewer enforces six style-agnostic UX invariants plus a Fluent 2 Calm Workbench baseline so operators can monitor and control remote Windows desktops with minimal chrome noise and high visual reliability.

- **Visual hierarchy and progressive disclosure**: Each panel or modal presents a single primary focal point. Details organize from outcome/summary first, contextual payload second, and raw technical metadata (such as target URIs, request IDs, and frame references) in aligned key-value grids or collapsible disclosures rather than flat walls of text.
- **Spatial rhythm and optical alignment**: All spacing, radii, and control heights derive from the 4 px spatial scale (`--space-1` through `--space-6`). Intra-group spacing remains tighter than inter-group separation; surface layering (`--surface-workspace`, `--surface-panel`, `--surface-raised`) replaces redundant box borders.
- **Typographic discipline and tabular numerals**: All text maps to the semantic type scale (`--font-size-micro` through `--font-size-heading`) without ad-hoc pixel sizes. Dynamic numeric readouts (sequence numbers, timestamps, millisecond durations, dimensions, coordinates) use `font-variant-numeric: tabular-nums`; long identifiers use monospace with clean truncation and copy or tooltip affordances.
- **Chromatic restraint and WCAG AA contrast**: Workbench chrome remains achromatic (`C = 0`) so color accuracy stays dedicated to the remote desktop stream and high-signal states (Human Takeover amber, error, blocked input, privacy withheld). Every text and status control meets WCAG 2.1 AA contrast (`>= 4.5:1` for body text, `>= 3:1` for large text and UI components) and pairs color with icon or text labels.
- **Complete UI states and immediate feedback**: Every view defines explicit Empty, Loading, Error, and Populated states. Operations exceeding ~300 ms display immediate progress, active backend stages, elapsed time, wait expectations, and a cancel path. High-risk actions require explicit confirmation or clear visual separation.
- **Fluid containment**: Panels hosted inside Dockview adapt cleanly across narrow and wide container widths using CSS Grid and container queries without unintended horizontal overflow or nested double scrollbars.

## viewer-declarative-quality-gates

Design system adherence is enforced mechanically rather than by convention alone.

- **Token single source of truth**: `apps/viewer/design-tokens.json` (W3C DTCG format) is the canonical source for all colors, surfaces, spacing, typography, radii, and motion. `apps/viewer/src/generated/tokens.css` is generated deterministically from it and checked for zero drift in CI.
- **Scoped typed styles**: Viewer components use CSS Modules (`*.module.css`) with TypeScript type checking so misspelled or stale class names fail at compile time; global component styling is disallowed outside base resets and Dockview theme bindings.
- **Static style and accessibility lint**: Stylelint rejects raw hex/rgb colors, raw font sizes, raw radii, raw z-indexes, and off-scale magic spacing inside component stylesheets; Biome enforces accessibility semantics (`a11y`) and rejects static inline `style` attributes used to bypass tokens (only dynamic layout/coordinate variables are permitted).
- **Rendered aesthetic invariants**: The real-browser E2E smoke test verifies rendered WCAG AA contrast and ARIA accessibility via `axe-core`, zero horizontal overflow (`scrollWidth <= clientWidth`), zero unresolved CSS custom properties, and zero collapsed (`0x0`) visible interactive controls.
