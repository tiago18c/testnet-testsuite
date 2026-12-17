# mtm — Claude Code notes

Solana **testnet** traffic-testing stack (testnet is the target, not devnet — the goal
is exercising testnet itself). Rust workspace; the only on-chain program is the
teardown janitor in `programs/janitor` (Pyth pull oracle instead of a custom one).

## Commands

- `just check` / `just lint` / `just test` / `just fmt` — standard gates (rust + ts); CI runs `just ci`
- `just oracle [profile]` — run the oracle directly (profile: `local` | `testnet`)
- `just up [profile]` / `just down` / `just logs [svc]` — containerized stack
  (oracle + prometheus + grafana via ops/compose.yaml; local profile expects
  surfpool running on the host)
- `just bootstrap-tokens[-dev]` — token bootstrap via doppler-managed secrets
- `just build-janitor [config]` / `just test-janitor` — the teardown janitor program
  (needs `cargo-build-sbf`; not part of `just ci`)
- `just scenario-dev` / `scenario-testnet` / `scenario-down` — market-making scenario
  (oracle + router + mm + flow + Prometheus/Grafana; bootstrap/scenario/README.md).
  Scenario ports: oracle 8180, router 8181, metrics 9180-9183, Prometheus 9190, Grafana 3100
- `just control-dev` / `control-testnet` + `just dashboard-build` — the dashboard
  (services/control on 8182 serving apps/dashboard; chain-watch API 8183, metrics
  9185; docs/dashboard-plan.md). `just scenario-watch-*` runs chain-watch alone

## Architecture rules

- Services must not depend on other service crates, only on `*-client` crates.
  Type homes: `Price` (i128 mantissa × 10^expo) in `crates/mtm-math`; `Symbol`,
  config loading, and `time::now_us()` in `crates/mtm-common`; the observation
  envelope (`PricePoint`/`PriceData`/`PriceSource`) in `crates/oracle-client`.
- Money math is fixed-point; never `f64` except display. Mantissas serialize as
  JSON strings. Timestamps are unix microseconds. See docs/pricing-types.md for
  the agreed design + per-source ingestion rules.
- Solana deps: granular crates only (solana-rpc-client etc.) — the
  solana-sdk/solana-client meta-crates have unresolvable version conflicts at 4.x.
  PQC branches (`pqc/*`): the workspace runs on the blueshift-gg solana-sdk
  `transaction-v2` fork via `[patch.crates-io]` at a pinned git rev (rpc-client
  4.5.1, rustc 1.99); `solana-rpc-client` and `solana-vote` are vendored with
  small v2-signature patches (vendor/README.md). Every transaction is v2, long-lived
  identities are ML-DSA-44 (8192-byte envelope, 3734 bytes per ML-DSA signature);
  new accounts use createAccountWithSeed, not a second keypair signer. See docs/pqc.md.
- On-chain programs live under `programs/` (the janitor is Pinocchio, in its own
  workspace built with `cargo-build-sbf`), each with a `<name>-interface` crate in
  `crates/` shared by the program and off-chain code.
