# macOS

Measured timings are samples, not guarantees.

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
