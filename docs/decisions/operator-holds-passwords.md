---
date: 2027-01-01
principles: [explicit-authority, privacy-by-omission]
specs: [session-discovery-and-auth, desktop-observe-and-input]
depends: [agent-operator-by-default, person-confirms-server-certificate]
---

# operator-holds-passwords

**Choice.** An agent works with passwords that it never sees. The daemon reads
them from a file that the operator names, signs in with them, and types a named
secret into the guest when the agent asks for it. No tool takes a password as an
argument for signing in, and none returns one.

`agent-operator-by-default` gives an agent everything that the operator can use,
so that the usual session works without setting up permissions. This takes one
thing back. A password that an agent holds goes to the provider of its model and
into transcripts, where nobody can recall it, and it opens more than this one
session. What the agent can do with the desktop stays the same.

**Cost & rejected.** The operator has to write a file before an agent can open a
Direct RDP session, where a sentence in the chat would do, and the passwords lie
in it unencrypted. An agent that wants a value can still get it, by reading the
file or by typing the secret into a visible field and looking: this keeps
passwords out of the ordinary path and does not hold back a hostile agent.
Passing the password as an argument was rejected even if marked as sensitive,
because the model writes it before any code can redact it. A vault of the
operating system was put off: every host has another one, and a file that only
the operator can read is enough to start with.

**Reopen if.** Operators give agents the password in the chat after all, because
the file is too much trouble, or one vault works the same way on all hosts.
