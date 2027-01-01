# Agent instructions

When you review a substantial pull request, read the goals, principles, decisions, specs and the diff before the author's rationale.

## Compass

This repository records its goals, principles, facts, decisions and specs in `docs/` with [Compass](https://github.com/codgician/compass).

- Before changing behavior, use the `compass` skill and read `docs/goals.md`, `docs/principles.md`, and the decisions and specs you touch.
- What someone has to know when they change certain code is a comment there, in words. Records hold what nobody would see there: goals and priorities, demands and conventions for other code, what was ruled out, and promises to others. Do not repeat records in this file or in other Markdown.
- Before handing off, run `.agents/skills/compass/scripts/compass check`.
