# Win32

## win32-ordinary-input-secure-desktop

Ordinary guest `SendInput` did not reach secure-desktop UAC. Mouse input sent by
the RDP client did, and approved the prompt.

- Context: 2026-12-27; UAC consent on the secure desktop. `SendInput` from an ordinary user-session process on a Windows guest (2026-10-25); RDP client input over `direct-rdp` to Windows 11 Enterprise 26H2 (26300.9457) with the default UAC settings.
- Evidence: During an active UAC secure-desktop elevation prompt on a Windows guest, Win32 `SendInput` calls from an ordinary interactive user-session process produced no activation on the consent dialog, consistent with Windows secure-desktop and User Interface Privilege Isolation (UIPI). A `desktop_input` click on Yes, sent by the RDP client, started the waiting `cmd.exe` at High integrity (`S-1-16-12288`). While the prompt was up, a companion at Medium integrity still answered and reported `secure_desktop`.
