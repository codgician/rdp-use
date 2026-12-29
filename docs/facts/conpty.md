# Windows pseudoconsole (ConPTY)

## conpty-redirected-parent-stdio

A console process started on a Windows pseudoconsole takes its parent's standard
handles when the parent's are redirected, so its output bypasses the
pseudoconsole. Setting `STARTF_USESTDHANDLES` with the three handles left null
prevents this.

- Context: 2026-12-26; `CreateProcessW` with `PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE` and handle inheritance off; GitHub-hosted Windows Server 2025 x64 and Windows 11 arm64 runners.
- Evidence: [microsoft/terminal#11276](https://github.com/microsoft/terminal/issues/11276), where a Windows Terminal maintainer names the flag. With the companion's stdout piped, PowerShell's output corrupted that pipe in [run 51963022601](https://github.com/codgician/rdp-use/actions/runs/51963022601); with the flag set, the same scenario passed on both runners in [run 51966593113](https://github.com/codgician/rdp-use/actions/runs/51966593113).
