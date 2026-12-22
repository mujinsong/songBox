# SongBox MoonBit Guest SDK

Reusable Core Wasm (`--target wasm`) Guest SDK for SongBox:

- `src/sdk`: MMIO control header, linear memory helpers, `ComplianceDFA` process guard automaton, Two-Layer `VerificationReport` assertions, and compact LLM error formatter.
- `src/host_bus`: Deterministic host virtual bus imports (`clock`, `rng`, `memfs`, `http_stub`, `outbox`).
- `src/finrisk_core`: Pure testable multi-turn financial customer support & AML risk-control environment (`tau-bench` equivalent).
- `src/finrisk_env`: `foreign_library` Wasm entrypoint (`guest_alloc`, `guest_free`, `guest_init`, `guest_step`, `guest_verify`, `guest_canonical_state`).
