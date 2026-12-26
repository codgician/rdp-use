---
date: 2026-12-14
principles: [explicit-authority, clean-extensible-architecture]
facts: [entra-msrdc-arm-client-isolation-and-sif]
specs: [session-discovery-and-auth]
supersedes: [devbox-lifecycle-via-devcenter-rest]
---

# native-rust-devcenter-oauth

**Choice.** Keep Azure Dev Box discovery (`project_list`, `box_list`,
`pool_list`, `box_get`) and explicit lifecycle mutations (`box_create`,
`box_power` for `start`/`stop`/`hibernate`) over Azure Dev Center REST
(`2024-02-01`) and Azure Resource Graph. Acquire Entra OAuth2 tokens natively
in Rust using PKCE. The embedded `rdp-use-desktop` WebView captures the
`nativeclient` redirect, or a local operator can supply a refresh token through
`POST /api/v1/devbox/auth/import`. The daemon stores the refresh token in a
dedicated mode-`0600` `devcenter-vault.json`, strictly separate from
`rdp-vault.json`. It caches access tokens in memory per resource and queries
Dev Centers concurrently. No Azure CLI (`az`) dependency remains.

Interactive sign-in defaults to `scope: all`: one FIDO2 touch signs in to
MSRDC, then the same embedded WebView captures the Dev Center authorization
code silently with `prompt=none` when Entra permits. The two `client_id` vaults
remain isolated on disk but rotate together within the same Conditional Access
sign-in frequency window. Dev Center-only sign-in remains available with
`rdp-use auth login --scope devcenter`.

**Cost & rejected.** Dev Center relies on Microsoft's first-party public client
ID (`04b07795-8ddb-461a-bbee-02f9e1bf7b46`) for ARM and Dev Center scopes. That
client cannot request the AVD scope or redeem an MSRDC refresh token. Creating
or powering a Dev Box remains an explicit operation because it can incur
charges or disrupt work. Rejected shelling out to `az`: it introduced an
external Python CLI dependency, added multi-second cold subprocess latency
on every discovery call, and kept authentication state outside `rdp-use`.

**Reopen if.** Tenants block the first-party public client ID for ARM or Dev
Center PKCE sign-in through `nativeclient`, requiring a tenant-registered app
client ID override.
