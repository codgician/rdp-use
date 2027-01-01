# FreeRDP

## freerdp-native-aad-connection

FreeRDP 3 connected natively through the AVD ARM gateway with `RdsAadAuth`. After
this FIDO2-backed connection, uncached guest token requests succeeded with FIDO
claims. Separately, FreeRDP 3.34.0 fixes OAuth TLS hostname validation.

- Context: 2026-12-10; FreeRDP 3 and Windows CloudAP on an Entra-joined Windows 11 Dev Box, with signed ARM launch settings, an AVD gateway bearer, and a target-specific proof-of-possession (PoP) token from FIDO2-backed Entra sign-in.
- Evidence: The live connection used `/sec:aad`. The trace recorded `GetCommonAccessToken` for the target `ms-device-service` scope with a PoP key ID. CloudAP rolled the guest primary refresh token (PRT); subsequent uncached silent Web Account Manager (WAM) requests succeeded with `amr: fido,rsa,mfa`. [FreeRDP GHSA-hxr8-g765-5ww6](https://github.com/FreeRDP/FreeRDP/security/advisories/GHSA-hxr8-g765-5ww6) identifies 3.34.0 as the patched release.
