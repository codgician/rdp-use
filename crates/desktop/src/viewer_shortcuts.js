// Injected into `rdp-use-desktop viewer`. While the takeover-armed desktop
// canvas (`data-interactive="true"`) has focus, WebView reload, close, and
// navigation chords must reach the guest instead of the host WebView. The
// capture-phase window listener runs before React's root listener. It cancels
// the default action and stops propagation, so the canvas's own key handler
// never receives a duplicate. It then forwards the chord through the
// `rdp-use-shell-shortcut` event that DesktopCanvas sends as one RDP key action.
// Chords with the Windows key are excluded because DesktopCanvas handles
// Meta taps and Meta chords itself. Every fresh document, `pagehide`, and
// window `blur` reports the canvas as unfocused, so the host keyboard grab
// never outlives the document or window focus that requested it.
(() => {
  if (window.top !== window || window.__rdpUseShellShortcuts) return;
  window.__rdpUseShellShortcuts = true;

  const releaseGrab = () =>
    window.ipc?.postMessage(JSON.stringify({ type: "canvas_focus", interactive: false }));
  releaseGrab();
  window.addEventListener("pagehide", releaseGrab);
  window.addEventListener("blur", releaseGrab);

  const reserved = new Set([
    "Ctrl+w",
    "Ctrl+Shift+w",
    "Ctrl+r",
    "Ctrl+Shift+r",
    "Ctrl+l",
    "Ctrl+t",
    "Ctrl+Shift+t",
    "Ctrl+n",
    "Ctrl+Shift+n",
    "Ctrl+p",
    "Ctrl+f",
    "Ctrl+Tab",
    "Ctrl+Shift+Tab",
    "Alt+Tab",
    "Alt+Shift+Tab",
    "Alt+F4",
    "Alt+ArrowLeft",
    "Alt+ArrowRight",
    "Alt+Home",
    "F5",
    "Shift+F5",
    "Ctrl+F5",
  ]);

  function baseKey(code) {
    if (/^Key[A-Z]$/.test(code)) return code.slice(3).toLowerCase();
    if (/^F([1-9]|1[0-2])$/.test(code) || code === "Tab" || code === "Home") return code;
    if (code === "ArrowLeft" || code === "ArrowRight") return code;
    return undefined;
  }

  window.addEventListener(
    "keydown",
    (e) => {
      if (e.metaKey || e.isComposing) return;
      const target = document.activeElement;
      if (!(target instanceof HTMLElement) || target.dataset.interactive !== "true") return;
      const base = baseKey(e.code);
      if (!base) return;
      const chord = `${e.ctrlKey ? "Ctrl+" : ""}${e.altKey ? "Alt+" : ""}${e.shiftKey ? "Shift+" : ""}${base}`;
      if (!reserved.has(chord)) return;
      e.preventDefault();
      e.stopImmediatePropagation();
      window.dispatchEvent(new CustomEvent("rdp-use-shell-shortcut", { detail: { chord } }));
    },
    true,
  );
})();
