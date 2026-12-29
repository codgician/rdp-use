# Microsoft Entra ID

## entra-msrdc-arm-client-isolation-and-sif

The tested ARM public client could not obtain AVD tokens, and its refresh
tokens were not interchangeable with MSRDC's. The tenant enforced a 12-hour
sign-in frequency, so signing in to each client at a different time can leave
one requiring reauthentication while the other can still refresh.

- Context: 2026-12-15; live Microsoft Entra ID OAuth 2.0 probe in one tenant with the ARM public client `04b07795-8ddb-461a-bbee-02f9e1bf7b46` and MSRDC `a85cf173-4192-42f8-81fa-777a763e6e2c`.
- Evidence: The ARM client request for `https://www.wvd.microsoft.com/.default` returned `AADSTS65002` (first-party preauthorization required). The clients did not share a Family of Client IDs (FOCI): `foci` was `null`, and cross-client refresh-token redemption returned `AADSTS70000`. Conditional Access rejected refresh with `AADSTS70043`, `suberror: token_expired`, and a sign-in frequency of `43200s`.

## entra-fido-user-agent-gate

Entra's sign-in page offers FIDO2 only to user agents it recognizes. It does not
recognize the default WKWebView user agent, and does recognize Safari's.

- Context: 2026-12-27; `organizations` authorize page for the MSRDC client, requested without signing in.
- Evidence: The page configuration contained `"fIsFidoSupported":true` for a macOS Safari user agent and for Chrome on Linux, and lacked it for the default WKWebView user agent.
