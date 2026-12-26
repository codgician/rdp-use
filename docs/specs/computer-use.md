## desktop-observe-and-input

`desktop_observe` captures the connected desktop as a full-resolution PNG by
default, without requiring the guest companion. Capture metadata identifies the
observation, capture time, frame dimensions, and full-desktop geometry. An
optional `region` crops locally; the result identifies the crop's origin in the
full frame. Observation does not send an RDP dynamic resize or force reduced
visual effects by default.

An optional `since` names a baseline owned by the same caller and compatible
with the current session generation and frame geometry. With a usable baseline,
the response reports `unchanged` if the pixels match or returns a PNG crop
bounding the changed pixels, located in full-desktop coordinates. If the
baseline is no longer usable, it returns a full frame with `baselineReset: true`.
An optional bounded `settleMs` waits for paint quiet, not application readiness.

`desktop_input` validates a bounded batch of `click`, `double_click`, `drag`,
`scroll`, `key`, `type`, and `wait` actions before delivering any of them. The
batch requires a current observation and is rejected if its session generation
or desktop geometry is stale. Coordinates are physical pixels relative to the
full desktop's top-left, not the crop or scaled viewer. Actions run in order
and stop at the first incomplete action. Known per-action results are `done`,
`failed`, or `not_attempted`. The batch reports `completed` when all actions
finish, `stopped` when it stops at a known point, or `unknown` when delivery
cannot be established. Effects may be partial; observe again rather than
blindly replaying the batch.

Every `desktop_input` batch executes exclusively over the transport's native client-side input path (`rdp_client` in Phase 1). There is no guest-companion `SendInput` path or fallback switch; the companion focuses strictly on read-only desktop/window/UIA sensing and headless structured primitives (commands, ConPTY terminals, files, and loopback forwarding) to close the observability and automation gaps that native RDP input cannot cover. Transport-native delivery confirms only handoff to the RDP client, not guest receipt, focus, IME state, application consumption, or task success; callers must re-observe or query companion state to verify outcomes. There is no dedicated UAC auto-approval API, and automation clients must not approve UAC elevation without explicit operator authorization.

## desktop-windows-uia-and-clipboard

`window_list` returns a bounded set of descriptors with opaque references that
can expire, including titles, process names, bounds, and foreground state.
Title and process filters can be combined. A filtered call can wait for window
events up to a bound and returns current matches, possibly none, on timeout.
`window_activate` requests focus and verifies within a bounded wait that the
exact target became foreground; an owned dialog taking focus does not count.
Neither operation promises unobstructed visibility or application readiness.

`window_state` reads guest desktop sensing state (`desktopState` distinguishing
`interactive`, `secure_desktop`, `screensaver`, and `unavailable`, cursor position
and visibility, active keyboard layout, IME open/conversion state, and foreground
window metadata) alongside a bounded read-only Windows UI Automation snapshot.
`query` and `interactiveOnly` narrow the UIA result; `compact` reduces presentation
detail. Results report access errors and truncation explicitly, and report
`secure_desktop` / `unavailable` instead of failing silently when UAC or lock screen
is active. Indexes are read-only references local to one snapshot and cannot be used
as action selectors. Password values are suppressed unconditionally (including against
`query` probes); other fields may still contain secrets. This surface has no browser
JavaScript evaluation operation.

`clipboard_read` and `clipboard_write` explicitly use RDP text clipboard
redirection, separate from typing. Writing announces text without pasting it.
Reading may return cached text and does not prove that an application consumed
anything. A disabled clipboard channel is reported explicitly, not as empty text.

## guest-commands-and-terminals

`command_run` takes an explicit executable and argument list; it invokes no shell unless the caller names one. Non-idempotent mutations (`command_run`, `terminal_create`, and other state-changing guest operations) accept a caller- and target-bound `requestId`: exact retries recover the retained outcome, conflicting reuse of a `requestId` is rejected, and shared HTTP/MCP error codes distinguish pre-dispatch rejection from unknown delivery. Retained runs bound the execution deadline, returned output, and how long the call waits. Reaching the wait bound does not cancel the process. `elevated` runs under the authorized elevated companion; `limited` uses the signed-in user's Windows limited token and fails rather than escalating if that token is unavailable. A `detached` launch returns only process identity, with no retained output, exit tracking, deadline, or cancellation.

`command_stdin` sends text and optional EOF to a retained command; acceptance
is not proof the process read it. `command_read` resumes stdout and stderr
after the supplied cursor, reports retention gaps explicitly, and reports
actual process exit when observed. Absence of an exit result is not proof the
process is still running. `command_cancel` requests best-effort process-tree
cancellation and reports cleanup as observed, pending, or unknown. Pending or
unknown cleanup is not proof of termination.

`terminal_create` explicitly starts an interactive Windows ConPTY shell. Its
request ID is idempotent for the same caller and arguments: retries recover the
original outcome while it is retained, and conflicting reuse is rejected. An
unknown outcome is not proof that no shell was created.
`terminal_list`, reading, attaching, and reconnecting never create a shell.
`terminal_read` resumes from a cursor, reports retention gaps, and provides a
query-free screen presentation. `terminal_attach` streams resumable updates;
detaching ends the subscription, not the shell.

`terminal_control` grants input control to one writer at a time while allowing
many observers. Acquiring a new grant changes its epoch, so stale writers
cannot send input after losing control. A human can take over from an agent;
an agent cannot revoke a human's grant. `terminal_input` sends input and
`terminal_resize` changes terminal dimensions under the current grant. Neither
acknowledges application completion. `terminal_close` requests shell
termination under the current grant; callers must observe exit to confirm it.

## guest-files-and-loopback-forwarding

Guest file operations use absolute guest paths and the elevated companion's
filesystem permissions; they are not sandboxed. `file_read` returns a bounded
byte slice as UTF-8 or base64. Advance by the returned byte count. At EOF it
returns the SHA-256 of the whole file, not just the slice. `file_list` returns
a bounded list sorted by name and explicitly reports truncation.

`file_write` atomically publishes a single write or stages resumable chunks
identified by destination, final size, and SHA-256. Chunk acknowledgments report
the durable offset from which to resume. The final digest must match before
the staged file is published; reaching the final offset alone does not prove
publication. A different existing destination is not replaced without explicit
overwrite permission. Invalid or inaccessible paths, offset gaps, digest
mismatches, and overwrite conflicts are reported explicitly.

`port_forward_open` opens a session-authorized listener on host `127.0.0.1`
and relays connections over a dedicated RDP dynamic virtual channel to guest
`127.0.0.1` only. Callers cannot select either address. Forward and stream
counts and frame sizes are bounded. Opening confirms the listener is available,
not that the guest service exists. `port_forward_list` reports current
forwards, and `port_forward_close` closes a forward and its streams. Tunnel
loss or desktop close tears down the forwards; reconnect never restores them
automatically. Only open and close events are recorded; payloads are neither
inspected nor retained. This supports Chrome DevTools Protocol (CDP) access to
headed guest Edge in a dedicated browser profile without Windows firewall
changes.
