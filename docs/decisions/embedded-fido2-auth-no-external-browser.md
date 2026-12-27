---
date: 2026-12-13
principles: [explicit-authority, clean-extensible-architecture]
facts: [freerdp-native-aad-connection, freerdp-default-avd-client-id, cloudap-prt-strength-rollover, msrdc-native-client-token-flow, linux-broker-interactive-mfa, linux-webkitgtk-ctap2-fido2-bridge, macos-wkwebview-webauthn-entitlement, entra-fido-user-agent-gate, freerdp-aad-helper-pipe-protocol, entra-msrdc-arm-client-isolation-and-sif]
specs: [session-discovery-and-auth, desktop-shell-ergonomics]
supersedes: [zero-port-fido2-auth]
---

# embedded-fido2-auth-no-external-browser

**Choice.** Use operator-approved local FIDO2 sign-in with no external desktop
browser dependency, no browser extension, and no host-login TCP listener. Use
Microsoft's first-party MSRDC `client_id`
`a85cf173-4192-42f8-81fa-777a763e6e2c`, the same one FreeRDP uses by default, as
a proof-of-concept and reference premise, not a claim of third-party production
support. Use its HTTPS
`nativeclient` redirect with PKCE `S256` and OAuth state validation.

Capture the expected redirect exclusively inside an owned embedded renderer
(`crates/desktop`, built on Rust `tao` + `wry`: native WebView2 on Windows, and
WKWebView on macOS or WebKitGTK on Linux with a Rust `ctap-hid-fido2` USB HID
WebAuthn bridge), with `auth import` as the headless fallback. Never spawn or depend on an
external desktop browser such as Microsoft Edge (`msedge --remote-debugging-pipe`)
or Chrome for host sign-in. The no-port rule applies to host sign-in, not to
the session-authorized guest loopback CDP channel.

Keep the MSRDC and Dev Center `client_id` vaults separate on disk. By default
(`scope: all`), one FIDO2 touch signs in to MSRDC, then the same embedded
WebView uses the resulting Entra session to capture the Dev Center code
silently with `prompt=none`. If Entra requires interaction, continue in the same
window. Both vaults rotate together within the same Conditional Access sign-in
frequency window without sharing refresh tokens across clients.

Keep the rotating MSRDC refresh token (default lifetime 90 days, subject to
revocation and policy) and RSA-2048 PoP key in the local host vault. Refresh
silently where permitted; otherwise ask the operator to sign in again rather
than weaken MFA. Consent stays with the operator.

**Cost & rejected.** Rejects launching an external desktop browser
(`msedge --remote-debugging-pipe`) to satisfy the owner's hard constraint of
zero external browser or extension dependency. On Linux, this
requires building or invoking an owned embedded WebAuthn-capable WebView helper
(heavier than spawning a preinstalled browser) because the tested Linux broker
(`microsoft-identity-broker` 3.0.x WebKitGTK) does not offer WebAuthn FIDO2,
and Entra rejects localhost callbacks (`AADSTS50011`) and device-code flow
(`AADSTS50206`). On macOS, the bridge is needed because Apple reserves WebAuthn
in WKWebView for web browsers; it reaches USB security keys but not Touch ID or
other platform passkeys. A present guest PRT alone does not establish that silent guest
token requests will succeed.

**Reopen if.** Entra rejects this native FIDO2 flow under required tenant
policy, or `microsoft-identity-broker` / a supported headless protocol adds
native FIDO2 without a browser or embedded WebView.

**Verified.** Single-touch YubiKey login (`scope: all`, `amr: ["fido", "mfa"]`,
`phishingResistant: true` on both `rdp-vault.json` and `devcenter-vault.json`),
AVD discovery, live FreeRDP 3.34.2 `/sec:aad` `session_open` / `desktop_observe`
/ `desktop_input` / `session_close`, and guest PRT rollover (`AzureAdJoined:
YES`, `AzureAdPrt: YES`, `AzureAdPrtUpdateTime` rolled live at logon with
`Microsoft-Windows-AAD/Operational` Event 1280 VSM key rollover) are verified
end-to-end on an Entra-joined Dev Box (2026-12-15), from a Linux host.

**Unverified.** Sign in with a physical security key on a macOS host.
