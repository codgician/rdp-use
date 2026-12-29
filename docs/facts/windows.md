# Windows

## windows-dvc-open-without-admin

A process without administrator rights can open dynamic virtual channels in its
own RDP session.

- Context: 2026-12-27; `WTSVirtualChannelOpenEx` with `WTS_CHANNEL_OPTION_DYNAMIC` from a companion at Medium integrity (`S-1-16-8192`), signed in as a member of Administrators with UAC on; Windows 11 Enterprise 26H2 (26300.9457) and a GitHub-hosted Windows Server 2025 runner.
- Evidence: On both, the companion answered on its control and maintenance channels, and all five evaluation scenarios passed over `direct-rdp`; [run 51993482572](https://github.com/codgician/rdp-use/actions/runs/51993482572) for Windows Server. A standard user account was not tested.
