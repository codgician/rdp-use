---
date: 2027-01-01
principles: [clean-extensible-architecture, evidence-driven-evolution]
facts: [freerdp-dynamic-channels-thread, github-windows-runner-rdp]
specs: [session-discovery-and-auth]
---

# gnome-desktop-over-rdp

**Choice.** `direct-rdp` also reaches a GNOME desktop through its Remote Login.
GNOME comes first in time, but features are still designed for Windows: GNOME
gets what the same protocol gives, without a companion of its own.

The owner wants agents to have the desktop of his Linux machine first and
Windows machines later. That pulls against a project whose companion, commands
and UI Automation exist only for Windows, and against "do not implement
unrequested backends in advance". It is the same transport and not a second
backend, and it brings a real RDP server with a real desktop that one command
starts, on a Linux machine as well as in CI on every pull request.

**Cost & rejected.** The graphics pipeline is now in the path of every Direct RDP
session, also to Windows, and so is the code that follows a redirection. The
first version had a race that Windows sessions could have met as well. The test
takes 14 to 19 minutes of CI, more than any other job. Commands, files and UI
Automation do not work in such a guest. Staying with Windows alone was rejected:
it leaves out the desktop that is wanted first. A GitHub runner with Windows
accepts RDP too, but it exists only there, so a failure could not be repeated at
home. A second transport for Linux, such as VNC, was rejected for something that
RDP already does.

**Reopen if.** A change for GNOME breaks Windows or holds it up, or a test
against Windows covers the same in CI and the GNOME desktop is no longer used.

**Unverified.** No Windows session has run with the graphics pipeline that is now
in its path, and no real machine with GNOME was tried, only the VM of the test.
