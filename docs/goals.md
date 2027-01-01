# Goals

`rdp-use` should be fully usable by both sides: an AI agent works on a real
desktop through MCP, and a person watches, takes over, and reviews afterwards
what happened. The GNOME desktop of the owner's Linux machine comes first and
Windows machines follow; most features are still designed for Windows.

The usual session is an agent working while a person watches.

Each goal is a journey that works from end to end. Check a criterion only after
it ran against what it names. The mock worker is neither an RDP server nor a
Windows guest.

Until the first release, change interfaces, formats, and stored data freely. Do
not add compatibility layers or migrations for earlier versions.

## Active — An AI agent safely operates a real desktop, GNOME first and then Windows

- [x] An agent has full control by default, and the daemon can tell its actions
      from a person's. While a person has taken over, the agent can see that, and
      its mouse, keyboard, clipboard, and window actions are turned away instead
      of colliding with the person's.
- [x] The operator chooses how much recordings keep. Development runs keep
      everything on this machine, and recordings stay readable after a daemon
      restart.
- [x] An agent opens a `direct-rdp` session with a pinned certificate and the
      credentials that the operator gave the daemon, using only the arguments
      that `tools/list` declares. No tool takes a password.
- [ ] On a real Linux machine with GNOME, not a test VM, an agent signs in through
      Remote Login, opens an application, and types and saves a text through
      `desktop_input`. The saved file is read back on that machine, and no
      password appears in the agent's tool calls or results.
- [ ] No tool reports success for something it did not do. `port_forward_open` is
      withdrawn until it really listens on the host.
- [ ] CI connects the FreeRDP worker to a real RDP server and covers sign-in, a
      certificate mismatch, frames, input, and a lost connection.
- [ ] Every evaluation scenario passes on a Windows VM over `direct-rdp`,
      including one that clicks and types through `desktop_input` and reads the
      result back from the guest.
- [ ] Specs promise only operations and behavior that exist.

## Next — A person takes over smoothly and reviews past sessions

- [ ] The live desktop updates when the screen changes instead of at a fixed
      interval. Hover, double-click, Chinese and Japanese input methods, and the
      clipboard work in the viewer, and a lost session reconnects in place.
- [ ] After a daemon restart, the viewer opens past sessions and shows their
      steps, with screenshots where the recording kept them.
- [ ] One recorded run covers the whole journey: an agent works, a person takes
      over without the two colliding, the session closes, and the viewer replays
      it.

## Later — First release

- [ ] Release packages contain a worker that can connect.
- [ ] Port forwarding carries traffic between a host listener and a guest
      service, and stops when the session ends.
- [ ] The worker and the desktop shell work on Windows and macOS hosts, the shell
      through each system's own WebView.
- [ ] A manual pass on a Dev Box covers sign-in, clipboard, UI Automation,
      retained commands, and elevated companion install and rollback.

## Not scheduled

- Rewriting session ownership or the worker protocol, until a test or a
  measurement shows the current design is the problem
- Other transports behind the same interface, such as local KVM, Hyper-V, or VNC

## Out of scope

- A hosted multi-tenant intermediary
- Remote MicroVM credential handoff
- Non-Windows guest companions
