---
date: 2027-01-01
principles: [explicit-authority, privacy-by-omission]
specs: [session-discovery-and-auth, desktop-observe-and-input]
depends: [agent-operator-by-default, person-confirms-server-certificate]
---

# operator-holds-passwords

**Choice.** An agent works with passwords and other credentials that it never
sees. The daemon reads passwords from a file that the operator names, signs in
with them, and types a named secret into the guest when the agent asks for it.
For AVD it gets the tokens from its own vault. An agent cannot pass either when
it opens a session, over MCP or HTTP, and no tool returns one.

`agent-operator-by-default` gives an agent everything that the operator can use,
so that the usual session works without setting up permissions. This takes
sign-in material back. A password or token that an agent holds goes to the
provider of its model and into transcripts, where nobody can recall it, and it
opens more than this one session. What the agent can do with the desktop stays
the same.

**Cost & rejected.** The operator has to write a file before an agent can open a
Direct RDP session, where a sentence in the chat would do, and the passwords lie
in it unencrypted. An agent that has got AVD connection material elsewhere
cannot use it; only the operator can. An agent that wants a value can still get
it, by reading the file or by typing the secret into a visible field and
looking: this keeps passwords out of the ordinary path and does not hold back a
hostile agent. Passing the password as an argument was rejected even if marked
as sensitive, because the model writes it before any code can redact it. A vault
of the operating system was put off: every host has another one, and a file that
only the operator can read is enough to start with.

**Reopen if.** Operators give agents the password in the chat after all, because
the file is too much trouble, or one vault works the same way on all hosts.
