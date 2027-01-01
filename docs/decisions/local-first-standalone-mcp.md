---
date: 2026-12-11
principles: [clean-extensible-architecture, explicit-authority]
facts: [freerdp-native-aad-connection]
specs: [session-discovery-and-auth, viewer-live-and-replay]
---

# local-first-standalone-mcp

**Choice.** Ship `rdp-use` as a directly runnable, local-first MCP server with an
HTTP interface and a Web Viewer over the same core. The local host owns
execution, session state, and credentials. Native AVD launch and authentication
connect to Dev Box through its AVD and Entra services without a hosted
intermediary of our own: Microsoft's feed supplies a signed launch file for each
Dev Box that is assigned to the operator.

**Cost & rejected.** Distribute and maintain three public surfaces. MCP alone
would omit human inspection and standard HTTP integration; separate runtimes
would let behavior and policy diverge.
