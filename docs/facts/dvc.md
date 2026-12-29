# Dynamic virtual channels

Measured timings are samples, not guarantees.

## dvc-write-completion-cost

Overlapped guest-to-host dynamic virtual channel (DVC) writes had material
per-write completion latency in one transfer.

- Context: 2026-10-24; Windows RDP DVC on a Dev Box; one guest-to-host transfer used a separate write for the header and for each 1600-byte chunk.
- Evidence: Completion took about 80 ms per write in the sample. This is not a DVC protocol constant.
