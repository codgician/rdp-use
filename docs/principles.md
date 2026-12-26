# Principles

## clean-extensible-architecture

Keep one core with clear ownership and optional clients. Make it natural to add
remote or local desktop backends, such as VNC or local KVM. Keep the codebase lean
through good design, not by sacrificing structure for fewer lines of code.

- Boundary: Add abstractions only for real boundaries and clear ownership. Do not implement unrequested backends in advance.

## ground-truth-fidelity

Treat actual remote pixels and explicitly delivered input as ground truth.
Report real state and failures honestly, and do work proportional to actual
change.

- Boundary: Optimizations must not silently change remote layout, appearance, or input semantics. A connection or delivery acknowledgment does not prove guest task success.

## explicit-authority

Bind control to an authorized session and target. Keep durable credentials under
the operator's local custody and respect OS, tenant, and authentication-strength
boundaries.

- Boundary: Never silently downgrade authentication to connect. Viewers, debug channels, and automation clients confer neither consent nor elevation authority.

## evidence-driven-evolution

Record what happened and measure repeatable tasks with independent guest
readback; start with composable primitives and add complexity only for repeatable
failures demonstrated by evaluation.

- Boundary: Screenshots, API acknowledgments, and replays do not replace assertions about guest outcomes. Every semantic shortcut must justify its cost against a measured baseline.

## privacy-by-omission

Treat pixels, UI trees, terminal I/O, clipboard, and browser data as potentially
sensitive. The operator chooses how much a recording keeps, and it stays on their
machine. Use synthetic identities and inputs for shareable runs.

- Boundary: No setting records sign-in credentials or tokens. Share or export only content known to be safe, and omit the rest rather than relying on later redaction.
