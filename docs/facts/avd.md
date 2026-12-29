# Azure Virtual Desktop

Measured timings are samples, not guarantees.

## avd-arm-signed-launch

The Azure Virtual Desktop ARM feed supplied signed native launch settings for an
assigned Dev Box.

- Context: 2026-12-10; AVD ARM Feed API; `/api/arm/feeddiscovery` on `rdweb.wvd.microsoft.com` with an AVD bearer, `x-ms-user-agent`, and an account assigned an Entra-joined Dev Box.
- Evidence: Discovery returned a workspace feed with a signed `.rdpw` launch file. Inspection found signature metadata, `resourceprovider:s:arm`, `gatewayhostname`, `loadbalanceinfo`, `targetisaadjoined:i:1`, and `enablerdsaadauth:i:1`.

## avd-graphics-dirty-regions

Default RDP graphics over `[MS-RDPEGFX]` carried pixel changes without any of the
instrumented `[MS-RDPEGDI]` primary orders. Repaint extent depended on the action.

- Context: 2026-12-10; FreeRDP 3.33.1 with default EGFX and Entra-joined Windows 11 over the AVD ARM gateway; instrumented headless connection at 1600×1000, with a 2 s idle interval without a caret blink or clock tick.
- Evidence: No `GlyphIndex`, `FastGlyph`, `OpaqueRect`, `PatBlt`, `ScrBlt`, or `MemBlt` orders were recorded. Idle produced zero paint callbacks and zero changed pixels. Text in an existing dialog dirtied a 292×84 control bounding box; opening a top-level dialog over a maximized app dirtied the full surface.

## avd-resize-reflow

AVD dynamic resize reflowed open windows; it was not equivalent to cropping an
existing local frame.

- Context: 2026-12-10; FreeRDP 3.33.1 and AVD `[MS-RDPEDISP]` on an Entra-joined Windows 11 Dev Box; `DISPLAY_CONTROL_MONITOR_LAYOUT` changed 1600×1000 to 1024×640; launch settings advertised `dynamic resolution:i:1`.
- Evidence: With display control ready, the new dimensions arrived in about 402 ms and repaint settled in about 714 ms, with window reflow. The comparison reported under 1 ms for a crop of an existing local frame; it did not document crop sampling or include end-to-end encoding time.

## avd-reduced-effects

The `0x2f` RDP performance flags change desktop appearance rather than only
reducing graphics work.

- Context: 2026-12-10; FreeRDP 3.33.1 and Windows 11 AVD `[MS-RDPBCGR]`; A/B connections at 1600×1000 with default flags and `0x2f`, comparing the uncovered desktop and maximized Edge.
- Evidence: With `0x2f`, a solid background replaced the default wallpaper and theming was disabled; application content remained visible. The mask disables wallpaper, full-window drag, menu animations, theming, and cursor shadow.
