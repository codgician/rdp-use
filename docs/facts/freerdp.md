# FreeRDP

## freerdp-3-34-aad-jwk-thumbprint-order

FreeRDP 3.34.0 introduced a regression in `libfreerdp/core/aad.c`
(`json_rsa_param`), building the JWK thumbprint JSON in insertion order
`"e"`, `"n"`, `"kty"` instead of RFC 7638 lexicographic order `"e"`, `"kty"`,
`"n"`. Windows CloudAP rejected the resulting RDS AAD assertion with
`0xC0048557` (`STATUS_AAD_CLOUDAP_E_INVALID_BINDING_KEY_ID`) and
`0xD000006D` (`STATUS_LOGON_FAILURE`).

- Context: 2026-12-13; FreeRDP 3.34.0 on NixOS Linux connecting via `/sec:aad` through the AVD ARM gateway to three Entra-joined Windows 11 Dev Boxes.
- Evidence: Guest Event Log on one of them (`Microsoft-Windows-AAD/Operational` Event 1104 and `RdpCoreCDV/Operational` Event 226) recorded `0xC0048557` followed by `0xD000006D` on every attempt; comparing upstream FreeRDP `3.33.1` (`aad.c:707`, `"e","kty","n"`) against `3.34.0` (`aad.c:799-805`, `"e","n","kty"`) isolated the key-order regression, fixed upstream in [FreeRDP/FreeRDP#14368](https://github.com/FreeRDP/FreeRDP/pull/14368) (shipped in `3.34.1+` / `3.34.2`). With the RFC 7638 order restored, live connection to the same Dev Box succeeded (`open` 200, `observe` 200 returning 1280×800 PNG, `close` 200).

## freerdp-default-avd-client-id

FreeRDP signs in to Azure Virtual Desktop with Microsoft's MSRDC client ID
`a85cf173-4192-42f8-81fa-777a763e6e2c` unless told otherwise. The client ID this
project uses for Dev Center is not in its source.

- Context: 2026-12-26; FreeRDP 3.34.2 source, not a live sign-in.
- Evidence: [`libfreerdp/core/settings.c`](https://github.com/FreeRDP/FreeRDP/blob/3.34.2/libfreerdp/core/settings.c#L972-L973) sets it as the default `FreeRDP_GatewayAvdClientID`; a search of the source tree for the Dev Center client `04b07795-8ddb-461a-bbee-02f9e1bf7b46` finds nothing.

## freerdp-native-aad-connection

FreeRDP 3 connected natively through the AVD ARM gateway with `RdsAadAuth`. After
this FIDO2-backed connection, uncached guest token requests succeeded with FIDO
claims. Separately, FreeRDP 3.34.0 fixes OAuth TLS hostname validation.

- Context: 2026-12-10; FreeRDP 3 and Windows CloudAP on an Entra-joined Windows 11 Dev Box, with signed ARM launch settings, an AVD gateway bearer, and a target-specific proof-of-possession (PoP) token from FIDO2-backed Entra sign-in.
- Evidence: The live connection used `/sec:aad`. The trace recorded `GetCommonAccessToken` for the target `ms-device-service` scope with a PoP key ID. CloudAP rolled the guest primary refresh token (PRT); subsequent uncached silent Web Account Manager (WAM) requests succeeded with `amr: fido,rsa,mfa`. [FreeRDP GHSA-hxr8-g765-5ww6](https://github.com/FreeRDP/FreeRDP/security/advisories/GHSA-hxr8-g765-5ww6) identifies 3.34.0 as the patched release.

## freerdp-aad-helper-pipe-protocol

FreeRDP 3 can delegate `nativeclient` redirect capture to a separate helper process.
A JSON-RPC `navigate` request and its response travel over two dedicated anonymous
pipes; OAuth code extraction and token exchange stay in FreeRDP. The project
ships native WebView and Chromium-based Qt `QWebEngineView` helper implementations.

- Context: 2026-12-11; FreeRDP 3 upstream `master`, documented optional AAD helper path, not a live authentication or SSO test.
- Evidence: The [upstream AAD helper protocol](https://github.com/FreeRDP/FreeRDP/blob/master/client/common/aad-helper-protocol.md) specifies the two pipes, demonstrates `navigate` with the HTTPS `nativeclient` redirect, and lists both helper implementations and their build options.

## freerdp-client-context-handlers

FreeRDP 3.34 always loads its `ainput` dynamic channel. Its
`freerdp_client_OnChannelConnectedEventHandler` helper aborts the process for
`ainput`, touch, `encomsp`, and RemoteApp channels unless the context extends
`rdpClientContext` and has client entry points. For geometry and video channels
it needs only a plain `rdpContext`.

- Context: 2026-12-27; FreeRDP 3.34.2 from nixpkgs on macOS 27.4 arm64, connecting with NLA to an IronRDP server that offers `ainput`.
- Evidence: The worker aborted in `winpr_int_assert` under that helper right after sign-in, on every attempt. [`client/common/client.c`](https://github.com/FreeRDP/FreeRDP/blob/3.34.2/client/common/client.c) checks the context size and entry points. With only geometry and video forwarded, the same server delivered frames and received mouse, Unicode, and key input.

## freerdp-dynamic-channels-thread

Unless `FreeRDP_SynchronousDynamicChannels` is set, FreeRDP handles dynamic
channels in a thread of its own. With the graphics pipeline on, that thread draws
into the GDI framebuffer and frees it when the desktop changes its size, so a
lock around `freerdp_check_event_handles` does not protect a reader of the
framebuffer.

- Context: 2027-01-01; FreeRDP 3.34.2 from nixpkgs on Linux x86_64.
- Evidence: [`channels/drdynvc/client/drdynvc_main.c`](https://github.com/FreeRDP/FreeRDP/blob/3.34.2/channels/drdynvc/client/drdynvc_main.c) starts the thread when the setting is off. With `gdi_ResetGraphics` called from a second thread while the worker copied screenshots, AddressSanitizer reported a heap use after free, and the program crashed in three of three runs without it.

## freerdp-rdpdr-release-drive-loading

FreeRDP 3 required `instance->LoadChannels = freerdp_client_load_channels` and
clearing `DrivesToRedirect` imported from an AVD `.rdpw` file before registering
a single device channel (`drive`, `RdpUseRelease`, `<dir>`) so only the bundled
read-only release drive mounted at `\\tsclient\RdpUseRelease`.

- Context: 2026-12-15; FreeRDP 3.34.2 on NixOS Linux connecting via AVD ARM gateway (`/sec:aad`) to an Entra-joined Windows 11 Dev Box (`rdp-sxs260828700`, `fDisableCdm = 0`).
- Evidence: Without `LoadChannels = freerdp_client_load_channels`, static channel `rdpdr` was never loaded and `\\tsclient\RdpUseRelease` failed with `ERROR_BAD_NETPATH` (`net view \\tsclient` Error 53). Registering `freerdp_client_load_channels`, explicitly clearing `FreeRDP_DrivesToRedirect` / `RedirectDrives` / `RedirectHomeDrive`, and adding the single read-only `RdpUseRelease` device channel mounted `\\tsclient\RdpUseRelease` cleanly and exposed only the bundled companion artifacts.
