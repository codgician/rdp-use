# GitHub-hosted runners

Measured timings are samples, not guarantees.

## github-windows-runner-rdp

A GitHub-hosted `windows-2025` runner accepts RDP connections from a Linux client
in its own WSL 2. Its image elevates administrators without a UAC prompt until
`ConsentPromptBehaviorAdmin` is set back to 5.

- Context: 2026-12-27; standard runner of a private repository; a new local administrator, Network Level Authentication required, target address taken from the WSL default route.
- Evidence: The FreeRDP worker signed in, refused a wrong certificate fingerprint, captured the desktop, and saw the UAC prompt in [run 51993482572](https://github.com/codgician/rdp-use/actions/runs/51993482572). The job took 166 s with a package built earlier. The image sets the value to 0 in [Configure-BaseImage.ps1](https://github.com/actions/runner-images/blob/main/images/windows/scripts/build/Configure-BaseImage.ps1).
