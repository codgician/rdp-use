# Windows CloudAP

## cloudap-prt-strength-rollover

During one reconnect with an eight-day-old host token without `fido`, guest
CloudAP recorded a VSM key rollover, then uncached silent WAM requests failed
with `AADSTS50076` while a guest PRT remained present. This comparison did not
isolate authentication strength from authentication age.

- Context: 2026-12-09; Windows CloudAP and Microsoft Entra ID; Windows App web client on an Intune-enrolled Linux host whose broker token carried `amr: rsa,mfa` with eight-day-old `auth_time`; the Entra-joined Windows 11 Dev Box had previously returned `amr: fido,rsa,mfa` on silent guest token acquisition.
- Evidence: `Microsoft-Windows-AAD/Operational` Event 1280 (`VSM key rollover`) appeared at reconnect, followed by `UserInteractionRequired` / `AADSTS50076` from uncached silent WAM requests for ARM, Graph, and Dev Center. `dsregcmd /status` still showed `AzureAdPrt: YES`.
