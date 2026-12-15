# Phase 2 Stretch Scenario (C16) — Deferred, Gap G-07

C16 `ledger_atheneum_stub` is marked optional/stretch in
`phase2/parity/CASES.md` and is intentionally **not** present under
`phase2/parity/scenarios/`, so `run_parity.py --all` runs the 34 required
non-stretch scenario files (C01–C35 with C16 deferred; C26 covers both its
Fixture A and Fixture B inside one workspace).

Reason for deferral (honest contract issue found while authoring fixtures):

1. At-present-atheneum behavior is explicitly out of the required G2 slice
   (PARITY_CONTRACT §12 G-07 / D-11); absent-DB local-first ledger behavior is
   covered by C13–C15.
2. A parity-suitable C16 stub would persist the hash chain through the
   `atheneum memory-store <db> ledger_<session> <chain-json> ...` call. The
   oracle's sealed receipt `argv` includes that `<chain-json>` string, which
   contains the volatile `timestamp` and `entry_hash` fields. PARITY_CONTRACT
   §8.2 normalizes timestamps and payload `entry_hash` placeholders, but has no
   rule for content-dependent `entry_hash` hex values embedded inside receipt
   `argv` JSON strings. Adding such a rule would be a contract change; without
   it, two independent C16 runs (oracle vs Rust) would diverge on
   normalization even when both sides are correct.

Owner / follow-up: ledger + integrations implementer under gap G-07, with a
contract clarification for normalizing atheneum-store receipt argv chain JSON
if C16 is promoted into the required parity set.
