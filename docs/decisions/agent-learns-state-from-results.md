---
date: 2026-12-27
principles: [ground-truth-fidelity]
specs: [session-connection-lifecycle]
depends: [agent-operator-by-default]
---

# agent-learns-state-from-results

**Choice.** An agent must be able to rely on knowing what it can do, also when
that changes in the middle of a session. The MCP server remembers what it last
told the agent about each session and adds a note to the next tool result when
something changed. A tool result is the one thing every MCP client passes on to
the model. The list of tools stays the same, and a tool that cannot work says why.

**Cost & rejected.** Each tool call makes one more local request, and the agent
hears about a change with its next call, not at the moment it happens. Changing
the list of tools and sending `notifications/tools/list_changed` was rejected: one
list serves every session, sessions can differ, and the protocol does not make a
client tell the model. Leaving it to `session_list` was rejected because the agent
would have to guess when to ask.

**Reopen if.** MCP clients reliably pass a server's notifications to the model.
