---
date: 2026-12-26
principles: [explicit-authority]
specs: [viewer-live-and-replay, desktop-observe-and-input]
---

# agent-operator-by-default

**Choice.** Give the AI agent the operator's authority by default, because the
usual session is an agent working while a person watches. Takeover keeps the two
from colliding; it is not a permission boundary.

The daemon tells the agent's actions from a person's and records which is which.
While a person has taken over, the agent can see that, and actions that would
collide with the person's are turned away with that reason: mouse, keyboard,
clipboard, and window focus. Commands, files, and the agent's own terminals keep
working.

Two things stay out of its hands, because its word or its memory is the wrong
place for them. Confirming a server's certificate stays with a person; see
`person-confirms-server-certificate`. Passwords stay with the operator, and the
agent uses them without seeing them; see `operator-holds-passwords`.

**Cost & rejected.** Takeover does not protect against a hostile agent, and an
agent can use everything else that the operator can, including creating a Dev Box
that costs money. A restricted agent identity that is refused every change during a
takeover would be safer, but it would stop work that does not disturb the person
and would need permissions set up before the usual session works at all.

**Reopen if.** Agents the operator does not trust need to connect, or work that
continues during a takeover disturbs the person.
