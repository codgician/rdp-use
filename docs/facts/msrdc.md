# MSRDC client

## msrdc-native-client-token-flow

The tested MSRDC public client accepted native-client PKCE and rotated its refresh
token when issuing AVD gateway bearer and target PoP tokens. The tested localhost
redirect and target device-code request were rejected.

- Context: 2026-12-10; Microsoft Entra ID OAuth 2.0, MSRDC client `a85cf173-4192-42f8-81fa-777a763e6e2c`, an account assigned a Dev Box, an active desktop Edge FIDO2 sign-in, and an RSA-2048 target PoP key.
- Evidence: The HTTPS `nativeclient` redirect worked with PKCE `S256` and `offline_access`; `prompt=none` returned a code in the active Edge session. Refresh rotated the token and issued an AVD gateway bearer and a fresh `ms-device-service` PoP token with `amr: fido,rsa,mfa`. Entra rejected `http://localhost` with `AADSTS50011` and the target device-code request with `AADSTS50206`. Microsoft documents the [authorization code flow](https://learn.microsoft.com/en-us/entra/identity-platform/v2-oauth2-auth-code-flow#request-an-authorization-code) and [default 90-day refresh-token lifetime](https://learn.microsoft.com/en-us/entra/identity-platform/refresh-tokens#token-lifetime), subject to revocation and applicable policy.
