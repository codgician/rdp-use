# Facts

These observations are scoped to the noted dependencies and conditions. Measured
timings are samples, not guarantees.

## avd-arm-signed-launch

The Azure Virtual Desktop ARM feed supplied signed native launch settings for an
assigned Dev Box.

- Context: 2026-12-10; AVD ARM Feed API; `/api/arm/feeddiscovery` on `rdweb.wvd.microsoft.com` with an AVD bearer, `x-ms-user-agent`, and an account assigned an Entra-joined Dev Box.
- Evidence: Discovery returned a workspace feed with a signed `.rdpw` launch file. Inspection found signature metadata, `resourceprovider:s:arm`, `gatewayhostname`, `loadbalanceinfo`, `targetisaadjoined:i:1`, and `enablerdsaadauth:i:1`.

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

## cloudap-prt-strength-rollover

During one reconnect with an eight-day-old host token without `fido`, guest
CloudAP recorded a VSM key rollover, then uncached silent WAM requests failed
with `AADSTS50076` while a guest PRT remained present. This comparison did not
isolate authentication strength from authentication age.

- Context: 2026-12-09; Windows CloudAP and Microsoft Entra ID; Windows App web client on an Intune-enrolled Linux host whose broker token carried `amr: rsa,mfa` with eight-day-old `auth_time`; the Entra-joined Windows 11 Dev Box had previously returned `amr: fido,rsa,mfa` on silent guest token acquisition.
- Evidence: `Microsoft-Windows-AAD/Operational` Event 1280 (`VSM key rollover`) appeared at reconnect, followed by `UserInteractionRequired` / `AADSTS50076` from uncached silent WAM requests for ARM, Graph, and Dev Center. `dsregcmd /status` still showed `AzureAdPrt: YES`.

## msrdc-native-client-token-flow

The tested MSRDC public client accepted native-client PKCE and rotated its refresh
token when issuing AVD gateway bearer and target PoP tokens. The tested localhost
redirect and target device-code request were rejected.

- Context: 2026-12-10; Microsoft Entra ID OAuth 2.0, MSRDC client `a85cf173-4192-42f8-81fa-777a763e6e2c`, an account assigned a Dev Box, an active desktop Edge FIDO2 sign-in, and an RSA-2048 target PoP key.
- Evidence: The HTTPS `nativeclient` redirect worked with PKCE `S256` and `offline_access`; `prompt=none` returned a code in the active Edge session. Refresh rotated the token and issued an AVD gateway bearer and a fresh `ms-device-service` PoP token with `amr: fido,rsa,mfa`. Entra rejected `http://localhost` with `AADSTS50011` and the target device-code request with `AADSTS50206`. Microsoft documents the [authorization code flow](https://learn.microsoft.com/en-us/entra/identity-platform/v2-oauth2-auth-code-flow#request-an-authorization-code) and [default 90-day refresh-token lifetime](https://learn.microsoft.com/en-us/entra/identity-platform/refresh-tokens#token-lifetime), subject to revocation and applicable policy.

## entra-msrdc-arm-client-isolation-and-sif

The tested ARM public client could not obtain AVD tokens, and its refresh
tokens were not interchangeable with MSRDC's. The tenant enforced a 12-hour
sign-in frequency, so signing in to each client at a different time can leave
one requiring reauthentication while the other can still refresh.

- Context: 2026-12-15; live Microsoft Entra ID OAuth 2.0 probe in one tenant with the ARM public client `04b07795-8ddb-461a-bbee-02f9e1bf7b46` and MSRDC `a85cf173-4192-42f8-81fa-777a763e6e2c`.
- Evidence: The ARM client request for `https://www.wvd.microsoft.com/.default` returned `AADSTS65002` (first-party preauthorization required). The clients did not share a Family of Client IDs (FOCI): `foci` was `null`, and cross-client refresh-token redemption returned `AADSTS70000`. Conditional Access rejected refresh with `AADSTS70043`, `suberror: token_expired`, and a sign-in frequency of `43200s`.

## linux-broker-interactive-mfa

The Linux broker supports certificate-based authentication, including smart cards
and PIV. Its embedded interactive sign-in did not offer WebAuthn FIDO2 in the
observed setup.

- Context: 2026-12-10; `microsoft-identity-broker` 3.0.x, broker-owned sign-in on an Intune-enrolled Linux host, not desktop Edge sign-in.
- Evidence: The embedded WebKitGTK window did not offer WebAuthn FIDO2; the returned claims included `rsa,mfa`, not `fido`. Microsoft's [Linux SSO guide](https://learn.microsoft.com/en-us/entra/identity/devices/sso-linux#enabling-phish-resistant-mfa-prmfa-on-linux-devices) and [broker release notes](https://learn.microsoft.com/en-us/entra/identity/devices/whats-new-linux#301---march-31-2026---ga-major-release) document smart card, CBA, and PIV support.

## linux-webkitgtk-ctap2-fido2-bridge

An embedded `wry` / WebKitGTK window on Linux with a standard Chromium
User-Agent and a `navigator.credentials.get` IPC bridge to Rust `ctap-hid-fido2`
completed interactive physical YubiKey FIDO2 sign-in against Microsoft Entra ID
and captured the `nativeclient` redirect with zero external browser, zero
extension, and zero host-login TCP listener.

- Context: 2026-12-15; NixOS Wayland host, `wry` 0.51 / WebKitGTK 2.54.3 (`WEBKIT_DISABLE_DMABUF_RENDERER=1`), `ctap-hid-fido2` 3.6.1 over `/dev/hidraw0` (`Yubico YubiKey FIDO+CCID`), FreeRDP `3.34.2`, MSRDC (`a85cf173-4192-42f8-81fa-777a763e6e2c`) + Dev Center (`04b07795-8ddb-461a-bbee-02f9e1bf7b46`).
- Evidence: Entra redirected FIDO2 authentication to `https://login.microsoft.com/<tenant>/fido/get` with `rpId=login.microsoft.com` and `uv=required`. Single-touch `scope=all` login completed YubiKey CTAP2 assertion, chained same-WebView `prompt=none` Dev Center authorization, and synchronized `issuedAt` across `rdp-vault.json` (`amr: ["fido", "mfa"]`, `phishingResistant: true`) and `devcenter-vault.json`; live MCP `box_list` returned 4 Dev Boxes; live FreeRDP `3.34.2` `/sec:aad` `session_open` + `desktop_observe` + `desktop_input` on a Dev Box confirmed `AzureAdJoined: YES`, `AzureAdPrt: YES`, `AzureAdPrtUpdateTime: 2026-12-15 07:12:14.000 UTC`, and Event 1280 VSM PRT key rollover.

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

## nixpkgs-freerdp-darwin-shadow-server

The locked nixpkgs cannot build FreeRDP's shadow server on macOS. FreeRDP builds
there with the package's own `buildServer = false` option.

- Context: 2026-12-27; nixpkgs `cdaea047fcab`, FreeRDP 3.34.2, Apple SDK 14.4, `aarch64-darwin`.
- Evidence: `server/shadow/Mac/mac_clipboard.m` failed to compile because `NSPasteboard.accessBehavior` is missing from that SDK. The unpatched source built without the servers.
- Probe: `nix build --inputs-from . nixpkgs#freerdp`

## macos-first-launch-assessment

macOS can take seconds to start a newly built or installed program the first
time, and longer when the libraries it loads are new too. Later starts are fast.

- Context: 2026-12-27; macOS 27.4 arm64, `rdp-worker` linked to FreeRDP 3.34.2 from the Nix store.
- Evidence: On first launch after the build, the worker did not say hello within 5 s in any of 11 tests; one of them then passed in 0.17 s unchanged. A freshly signed copy took 0.40 s to start, a copy with freshly signed direct libraries 1.41 s, and each took 0.07 s the second time.

## macos-wkwebview-webauthn-entitlement

A WKWebView rejects WebAuthn for a site the app does not own unless Apple has
granted the app its web browser entitlement, which only web browsers can get.

- Context: 2026-12-27; macOS 27.4, `wry` 0.51, unentitled binary, a page on `login.microsoft.com` with that host as `rpId`.
- Evidence: `navigator.credentials.get` was rejected with `NotAllowedError`, and a page script could replace `navigator.credentials`. Apple's [entitlement page](https://developer.apple.com/documentation/bundleresources/entitlements/com.apple.developer.web-browser.public-key-credential) lists the browser criteria.

## entra-fido-user-agent-gate

Entra's sign-in page offers FIDO2 only to user agents it recognizes. It does not
recognize the default WKWebView user agent, and does recognize Safari's.

- Context: 2026-12-27; `organizations` authorize page for the MSRDC client, requested without signing in.
- Evidence: The page configuration contained `"fIsFidoSupported":true` for a macOS Safari user agent and for Chrome on Linux, and lacked it for the default WKWebView user agent.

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

## win32-ordinary-input-secure-desktop

Ordinary guest `SendInput` did not reach secure-desktop UAC. Mouse input sent by
the RDP client did, and approved the prompt.

- Context: 2026-12-27; UAC consent on the secure desktop. `SendInput` from an ordinary user-session process on a Windows guest (2026-10-25); RDP client input over `direct-rdp` to Windows 11 Enterprise 26H2 (26300.9457) with the default UAC settings.
- Evidence: During an active UAC secure-desktop elevation prompt on a Windows guest, Win32 `SendInput` calls from an ordinary interactive user-session process produced no activation on the consent dialog, consistent with Windows secure-desktop and User Interface Privilege Isolation (UIPI). A `desktop_input` click on Yes, sent by the RDP client, started the waiting `cmd.exe` at High integrity (`S-1-16-12288`). While the prompt was up, a companion at Medium integrity still answered and reported `secure_desktop`.

## windows-dvc-open-without-admin

A process without administrator rights can open dynamic virtual channels in its
own RDP session.

- Context: 2026-12-27; `WTSVirtualChannelOpenEx` with `WTS_CHANNEL_OPTION_DYNAMIC` from a companion at Medium integrity (`S-1-16-8192`), signed in as a member of Administrators with UAC on; Windows 11 Enterprise 26H2 (26300.9457) and a GitHub-hosted Windows Server 2025 runner.
- Evidence: On both, the companion answered on its control and maintenance channels, and all five evaluation scenarios passed over `direct-rdp`; [run 51993482572](https://github.com/codgician/rdp-use/actions/runs/51993482572) for Windows Server. A standard user account was not tested.

## github-windows-runner-rdp

A GitHub-hosted `windows-2025` runner accepts RDP connections from a Linux client
in its own WSL 2. Its image elevates administrators without a UAC prompt until
`ConsentPromptBehaviorAdmin` is set back to 5.

- Context: 2026-12-27; standard runner of a private repository; a new local administrator, Network Level Authentication required, target address taken from the WSL default route.
- Evidence: The FreeRDP worker signed in, refused a wrong certificate fingerprint, captured the desktop, and saw the UAC prompt in [run 51993482572](https://github.com/codgician/rdp-use/actions/runs/51993482572). The job took 166 s with a package built earlier. The image sets the value to 0 in [Configure-BaseImage.ps1](https://github.com/actions/runner-images/blob/main/images/windows/scripts/build/Configure-BaseImage.ps1).

## conpty-redirected-parent-stdio

A console process started on a Windows pseudoconsole takes its parent's standard
handles when the parent's are redirected, so its output bypasses the
pseudoconsole. Setting `STARTF_USESTDHANDLES` with the three handles left null
prevents this.

- Context: 2026-12-26; `CreateProcessW` with `PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE` and handle inheritance off; GitHub-hosted Windows Server 2025 x64 and Windows 11 arm64 runners.
- Evidence: [microsoft/terminal#11276](https://github.com/microsoft/terminal/issues/11276), where a Windows Terminal maintainer names the flag. With the companion's stdout piped, PowerShell's output corrupted that pipe in [run 51963022601](https://github.com/codgician/rdp-use/actions/runs/51963022601); with the flag set, the same scenario passed on both runners in [run 51966593113](https://github.com/codgician/rdp-use/actions/runs/51966593113).

## freerdp-rdpdr-release-drive-loading

FreeRDP 3 required `instance->LoadChannels = freerdp_client_load_channels` and
clearing `DrivesToRedirect` imported from an AVD `.rdpw` file before registering
a single device channel (`drive`, `RdpUseRelease`, `<dir>`) so only the bundled
read-only release drive mounted at `\\tsclient\RdpUseRelease`.

- Context: 2026-12-15; FreeRDP 3.34.2 on NixOS Linux connecting via AVD ARM gateway (`/sec:aad`) to an Entra-joined Windows 11 Dev Box (`rdp-sxs260828700`, `fDisableCdm = 0`).
- Evidence: Without `LoadChannels = freerdp_client_load_channels`, static channel `rdpdr` was never loaded and `\\tsclient\RdpUseRelease` failed with `ERROR_BAD_NETPATH` (`net view \\tsclient` Error 53). Registering `freerdp_client_load_channels`, explicitly clearing `FreeRDP_DrivesToRedirect` / `RedirectDrives` / `RedirectHomeDrive`, and adding the single read-only `RdpUseRelease` device channel mounted `\\tsclient\RdpUseRelease` cleanly and exposed only the bundled companion artifacts.

## dvc-write-completion-cost

Overlapped guest-to-host dynamic virtual channel (DVC) writes had material
per-write completion latency in one transfer.

- Context: 2026-10-24; Windows RDP DVC on a Dev Box; one guest-to-host transfer used a separate write for the header and for each 1600-byte chunk.
- Evidence: Completion took about 80 ms per write in the sample. This is not a DVC protocol constant.

## guest-edge-headed-cloudap-sso

Headed guest Edge obtained silent CloudAP SSO while new headless mode remained on
the mandatory sign-in page in the observed comparison.

- Context: 2026-12-10; Edge `158.0.4370.61` on an Entra-joined Windows 11 AVD Dev Box with `BrowserSignin=2` and a FIDO2-rolled CloudAP PRT; fresh profile directories and loopback CDP against the same Entra-protected app requiring a compliant device.
- Evidence: `--headless=new` remained at `edge://force-signin/` during a 10.5 s sample. Headed Edge reached the authenticated title and returned DOM readback via `Runtime.evaluate` over loopback CDP in about 3 s without a passkey prompt. This observation concerns Windows guest Edge, not Linux host sign-in.
