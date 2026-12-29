# Linux sign-in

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
