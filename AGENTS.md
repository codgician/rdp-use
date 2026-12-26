# Agent instructions

When you review a substantial pull request, read the goals, principles, decisions, specs and the diff before the author's rationale.

## Compass

This repository records its goals, principles, facts, decisions and specs in `docs/` with [Compass](https://github.com/codgician/compass).

- Before changing behavior, use the `compass` skill and read `docs/goals.md`, `docs/principles.md`, and the decisions and specs you touch.
- Records are the only place for reasons, outside behavior and lasting choices. Do not explain them in comments, in this file or in other Markdown; where code depends on one, write `@compass <slug>` in a comment.
- Before handing off, run `.agents/skills/compass/scripts/compass check`.
