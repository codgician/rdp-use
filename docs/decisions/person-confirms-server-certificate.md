---
date: 2026-12-27
principles: [explicit-authority]
specs: [session-discovery-and-auth, viewer-live-and-replay]
depends: [agent-operator-by-default]
---

# person-confirms-server-certificate

**Choice.** When nothing else vouches for a `direct-rdp` server's certificate, a
person confirms it once and the daemon remembers it. Windows makes a self-signed
certificate by default, and few people know its fingerprint before they connect,
so requiring the fingerprint up front only invited pasting in whatever the server
sent.

An agent cannot confirm a certificate, although it otherwise has the operator's
authority: it has no way of its own to tell whether a machine is the right one.
It learns only that a person has to act, never the fingerprint that the server
presented, because it could otherwise pass that back as `tlsFingerprint`. For the
same reason, its `tlsFingerprint` only narrows what is accepted and never vouches
for a server. The password of a session that an agent opens comes from the
operator's file, so the agent's word would send a secret that it may not see to
whatever answers at that address. The operator can vouch ahead of time, with a
fingerprint next to the password.

A certificate from an authority that the host trusts, for the right host name,
needs no confirmation. AVD gateways are already checked this way.

**Cost & rejected.** An agent working alone stops at the first connection to a
machine with a self-signed certificate until a person confirms it or the operator
adds the fingerprint to the file. A correct fingerprint that the operator passes on
through the agent is not enough, because the daemon cannot tell it from one that
the agent read off the server. One in the file also outlasts the certificate: when
the server renews it, confirming does not help until the file is changed. A person
who confirms without looking trusts whatever answered.
This prevents careless mistakes, not a hostile agent, which can read the
fingerprint or the operator's token on this machine by itself. Letting the agent
confirm would keep unattended runs going, but then the check would mean nothing.

**Reopen if.** Agents routinely have to connect to new machines with nobody
present.
