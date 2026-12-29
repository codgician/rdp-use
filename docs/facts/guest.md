# Windows guest

Measured timings are samples, not guarantees.

## guest-edge-headed-cloudap-sso

Headed guest Edge obtained silent CloudAP SSO while new headless mode remained on
the mandatory sign-in page in the observed comparison.

- Context: 2026-12-10; Edge `158.0.4370.61` on an Entra-joined Windows 11 AVD Dev Box with `BrowserSignin=2` and a FIDO2-rolled CloudAP PRT; fresh profile directories and loopback CDP against the same Entra-protected app requiring a compliant device.
- Evidence: `--headless=new` remained at `edge://force-signin/` during a 10.5 s sample. Headed Edge reached the authenticated title and returned DOM readback via `Runtime.evaluate` over loopback CDP in about 3 s without a passkey prompt. This observation concerns Windows guest Edge, not Linux host sign-in.
