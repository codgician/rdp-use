---
date: 2026-12-11
principles: [clean-extensible-architecture, explicit-authority]
specs: [viewer-live-and-replay, desktop-shell-ergonomics]
---

# rust-core-web-viewer-optional-shell

**Choice.** Put session ownership, authority, the credential vault, and public
operations in one headless Rust daemon. Share the Rust `protocol` crate between
host and Windows companion. Bundle the viewer and companion assets in the host
binary and serve the Web Viewer, a static React app, from it. Keep the transport
worker separate.

The optional native desktop shell (`rdp-use-desktop`, a Rust `tao` + `wry`
binary) hosts the same viewer in the platform WebView: WebKitGTK on Linux,
WebView2 on Windows, and WKWebView on macOS. Build shell features only on what
all three can support, and state any limit the operating system sets. The shell
adds in-process FIDO2
sign-in with redirect capture. While the takeover-armed desktop canvas has
focus, the shell also forwards keyboard shortcuts to the guest. On every
platform, it forwards WebView shortcuts such as `Ctrl+W`, `Ctrl+R`,
`Ctrl+Tab`, and `F5`. It forwards OS shortcuts such as `Alt+Tab` and the
Windows/Super key only on Linux X11 and on Wayland compositors with
`zwp_keyboard_shortcuts_inhibit_v1`. That forwarding uses a GTK seat grab that
ends on blur, navigation, or close. Windows and macOS keep OS-reserved
shortcuts local. The shell does not own session
state or change policy, and the headless CLI and daemon run without it.

**Cost & rejected.** Distribute an extra binary and verify platform-specific
WebView, input, and sign-in behavior. Making the shell mandatory would tie headless
operation to the UI lifecycle; a separate native viewer would duplicate the
viewer runtime; an Electron shell would ship a second browser
runtime and a Node main process just to host the same SPA.

Building the viewer takes Node. A framework that renders on a server, such as
Next.js, would need it at run time too, and with plain DOM code it would be hard
to keep the canvas, the step inspector, and the terminal in sync.

**Reopen if.** React is too slow for live frames even with the canvas kept apart
from it, or the bundle gets too large to ship.
