## trajectory-event-store

The local Rust daemon owns a structured, append-only event store for each session. By default, every action admission and result event records metadata only (operation, caller, target, session generation, request ID, timing, and outcome status) and omits sensitive arguments such as typed text, clipboard payloads, and command arguments. Storing before-and-after frame references, filtered UI Automation (UIA) snapshots, terminal I/O, or sensitive action arguments requires explicit retention policy approval *before append*, not redaction at export time. An unchanged frame reuses its recorded reference rather than storing another copy. The record distinguishes unchanged content from missing content (not available) and withheld content (not retained or disclosed under policy).

Permission to view a session live does not authorize retention or export. Shareable traces require an explicitly approved non-sensitive scope and synthetic inputs. For port forwards, `port_forward_open` and `port_forward_close` record lifecycle metadata only. The daemon never inspects or stores tunnel payloads.

## viewer-live-and-replay

The local Rust daemon binds HTTP and WebSocket listeners strictly to loopback (`127.0.0.1` / `::1`) and authenticates every MCP, HTTP, and WebSocket client before serving session data or accepting mutations (via a local credential bootstrap token, `Host` and WebSocket `Origin` validation, CSRF protection on state-changing HTTP routes, and target-scoped read/control grants). Human takeover authority derives from trusted caller identity, never a client-supplied label.

The viewer presents a Fluent 2-aligned, freely resizable and draggable DevTools workbench (`dockview`) rather than a fixed grid or separate replay screen (Slice 1 excludes evaluation views). Users may dock, split, stack as tabs, resize, float, pop out, or reset panes, and switch between System, Dark, and Light themes. Each active RDP session opens as its own `Desktop` tab so multiple sessions can be monitored side by side; closing a `Desktop` tab closes only the view and never terminates the underlying RDP session. Human takeover authority is scoped strictly per `Desktop` session tab (never as an ambiguous global toggle), with an amber visual frame on the armed desktop and a global summary indicator when any session is armed. Contextual panels (`Live Trajectory` + step/UIA inspector with `Follow Live`, `Terminals`, and `Port Forwards`) automatically follow the currently focused `Desktop` session and display the active target label; `Sessions` manages all active sessions and surfaces single-active-user `force: true` conflict confirmation and `withheld` privacy badges explicitly.

The interactive terminal panel renders the same query-free presentation as the attached CLI, not raw terminal output. The panel sends input and displays output only for the selected terminal. Switching targets or closing the viewer detaches the panel and stops its input without terminating the guest terminal. Opening or closing a viewer neither opens nor closes the underlying RDP session and does not affect other viewers or callers. Inspecting past steps in the trajectory never sends input to the guest, and historical entries grant no live execution authority.

Any interactive operation that may block longer than ~300 ms (opening an RDP/AVD session, starting or provisioning a Dev Box, interactive FIDO2/Dev Center sign-in, refreshing cloud discovery, file transfers, or companion updates) must provide immediate visible progress feedback, report the active backend stage and elapsed time for multi-step flows, state realistic wait expectations where applicable, and offer an explicit cancellation path rather than freezing a button silently. When an active session transitions to `interrupted`, the viewer surfaces a clear disconnection banner and a direct reconnect affordance rather than showing only raw error text.

## evaluation-guest-readback

The evaluation runner executes named, repeatable scenarios through the same
public MCP or HTTP interface as production callers, with no evaluation-only
execution path. Independent guest-side assertions verify outcomes by reading
back files, processes, UIA, or application state. Agent self-reports,
screenshots alone, and API delivery acknowledgments cannot establish a pass.

The runner produces comparable run summaries and event-level diffs against
prior baselines. Evaluations that use a live desktop or model are opt-in and
do not run in default CI.

## desktop-shell-ergonomics

The optional native desktop shell (`rdp-use-desktop`, built in Rust on `tao` +
`wry`) hosts the same Web Viewer SPA in a system WebView. It owns no session
state, credential vault, or policy. Headless CLI and daemon operations behave
the same without the shell.

For local FIDO2 sign-in, `rdp-use-desktop login` intercepts the expected
redirect inside its own embedded WebView without opening a local callback
listener or an external browser.

While the live desktop canvas has focus and Human Takeover is armed,
`rdp-use-desktop viewer` forwards keyboard shortcuts to the guest instead of
handling them locally. Which shortcuts reach the guest depends on the platform:

| Shortcuts | Linux X11 | Linux Wayland | Windows | macOS |
| --- | --- | --- | --- | --- |
| WebView shortcuts (`Ctrl+W`, `Ctrl+R`, `Ctrl+Tab`, `F5`, and similar) | Forwarded | Forwarded | Forwarded | Forwarded |
| OS shortcuts (`Alt+Tab`, Windows/Super key) | Forwarded | Forwarded if the compositor supports `zwp_keyboard_shortcuts_inhibit_v1` | Stay local | Stay local |

The viewer reports canvas focus to the shell. While that focus lasts, the shell
intercepts WebView reload, close, and navigation shortcuts and forwards them.
On Windows, WebView2 browser accelerator keys are off for the whole life of the
viewer WebView. On Linux, the shell also holds a GTK keyboard grab while the
canvas has focus. On Wayland, the grab needs the compositor's shortcut-inhibit
support. Windows and macOS keep OS-reserved shortcuts local; no platform hook
captures them.

The grab ends when the canvas loses focus, takeover is released, the window or
document loses focus, the page navigates or reloads, a new document loads, or
the shell exits. A new document never starts with an earlier document's grab.
Closing the window with its title-bar control always works.

In a plain browser, the viewer forwards the shortcuts that the browser lets a
page receive, including a standalone Windows-key tap. Shortcuts that the
browser or operating system reserves stay local.
