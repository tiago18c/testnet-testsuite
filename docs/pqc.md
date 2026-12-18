# PQC port: v2 transactions and ML-DSA-44 signers

The `pqc/*` branches move the whole workspace to the
[blueshift-gg/solana-sdk `transaction-v2`](https://github.com/blueshift-gg/solana-sdk/tree/transaction-v2)
fork (pinned by git rev in the root `Cargo.toml`), so the scenario can target
the PQC community cluster. There is no scheme switch: this revision is
PQC-only; an Ed25519 run uses an older revision.

| Branch         | What                                                                                                               |
| -------------- | ------------------------------------------------------------------------------------------------------------------ |
| `pqc/sdk`      | SDK fork, v2 transactions everywhere, ML-DSA-44 identities, 8 KiB packing, `scenario keygen`                       |
| `pqc/accounts` | new accounts at `createAccountWithSeed` addresses instead of a second (keypair) signer                             |
| `pqc/tokens`   | the TypeScript token bootstrap ported to Rust (`scenario tokens`), seed-derived mints                              |
| `pqc/scenario` | the `pqc` target (`config/scenario-pqc.toml`, low throughput), Ed25519 deploy fee payer, `scenario fund-authority` |

## Transactions

Every transaction is a SIMD-0759 v2 transaction (version byte 130): a v1
message (SIMD-0385; compute-unit limit, price and loaded-accounts limit live
in its config, not in ComputeBudget instructions) followed by typed
signatures, without a count byte.

| Signer    | Wire bytes per signature                          |
| --------- | ------------------------------------------------- |
| Ed25519   | 65 (scheme + 64)                                  |
| ML-DSA-44 | 3734 (scheme + bump + 1312 public key + 2420 sig) |

A transaction is at most 8192 bytes (`mtm_chain::MAX_TRANSACTION_BYTES`):
one ML-DSA signer leaves ~4458 bytes for the message, two leave ~724, three
do not fit. `mtm_chain::estimate_v2_size` gives the exact signed size before
signing, and `batch_to_fit` packs instruction groups into as few transactions
as fit (funding grants, wallet top-ups). The router compiles v2 messages and
enforces the same limit.

A v2 transaction has no Ed25519 first signature to key it by: its status key
is `VersionedTransaction::index_key()` (BLAKE3 txid, padded with `0xff` to 64
bytes). `solana-rpc-client` and `solana-vote` are vendored with a small patch
each for this (`vendor/README.md`).

## Keys

Long-lived identities are ML-DSA-44 (`mtm_chain::Identity`). The address is
the off-curve PDA `["typed-signer", [0x01], sha256(public key), bump]` of the
system program; the key is derived from a 32-byte seed
(`sha256("solana-ml-dsa-44-key-derive-v1" || seed)`). The secret format is

```
ml-dsa-44:<64 hex characters of the seed>
```

`scenario keygen [--out FILE]` makes one (the address goes to stderr),
`scenario pubkey VAR` prints a variable's address without echoing it. Scenario
wallets (makers, takers, arb bots) derive their seeds from `SCENARIO_SEED`.

Ed25519 stays where it must:

- the program upgrade authority (`KEYPAIR_PROGRAM_AUTHORITY`): the Agave CLI
  deploys and upgrades with it, and it now also pays for them (the faucet
  tops it up first with `scenario fund-authority`);
- program-ID keypairs and accounts a program requires as signers: the Orca
  whirlpools config, vaults and position mints, the Raydium position NFT mint.
  These are throwaway (or program) keypairs at 65 bytes each.

Everything else that used to create an account from a second keypair now
uses `createAccountWithSeed` with the payer as base (Manifest markets, token
mints), so no extra ML-DSA signature is needed.

## The `pqc` target

```sh
SCENARIO_RPC_URL=https://<cluster rpc> NO_DNA=1 just scenario-deploy-pqc
SCENARIO_RPC_URL=https://<cluster rpc> NO_DNA=1 just scenario-pqc
```

`config/scenario-pqc.toml` is deliberately small: JUP/USDC on each venue, one
maker per strategy and venue, two takers at about two swaps a minute, a 2-leg
searcher. It is for early findings, not load. The cluster has no public
endpoint, so `SCENARIO_RPC_URL` is required (`SCENARIO_WS_URL` too unless the
websocket is the https URL as wss). The Doppler config defaults to `pqc`
(`PQC_CONFIG` overrides).

There is no local validator or Surfpool build that verifies ML-DSA
signatures yet: the first end-to-end runs are on the cluster.

## Edgenet findings (2026-12-17, updated 2026-12-18)

The first PQC cluster is edgenet: RPC `https://edgenet.solana.com`, websocket
`wss://edgenet.solana.com`, gossip `edgenet.solana.com:8001`, Agave
`5.0.0-alpha.2`, airdrops without a practical limit.

Works:

- an ML-DSA-44-signed v2 memo landed (3882 bytes, fee 5000 lamports);
  `getSignatureStatuses`, `getTransaction` and `getSignaturesForAddress`
  accept the index key (`getTransaction` returns the full ML-DSA signature in
  `signatures`);
- since the 2026-12-18 reset, v2 transactions up to 8192 bytes are accepted
  and land (8125 and 8175-byte v2 transactions executed, fee 5000 lamports).
  `sendTransaction` and `getSignaturesForAddress` now answer with the bare
  BLAKE3 transaction ID in hex; status lookups accept both the hex ID and the
  base58 index key. `mtm-chain` ignores the send echo, so nothing changes;
- legacy Ed25519 transactions (the Agave CLI deploys) land.

Blocking or different:

- **Reset on 2026-12-18** (new genesis `wnK3YuJ…`, slot count restarted):
  balances, deployed programs and the canonical markets are gone; redeploy
  and re-run `scenario.sh up pqc`. Before the reset the RPC capped every
  transaction at the v1 4096 bytes, which blocked the scenario at the token
  mint (4104 bytes).
- **ML-DSA signing context changed.** The reset cluster verifies ML-DSA-44 with
  the signer's address as the FIPS 204 context string (SDK commit `68650ae`,
  "add signer account to mldsa context"); signatures made with the empty
  context fail with `SignatureFailure`. The SDK pin follows that commit.
- **Memo is a poor size probe.** It costs about 400 CU per memo byte, so a memo
  that fills an 8 KB transaction exhausts 1.4M CU (`ProgramFailedToComplete`)
  however it is split across instructions.
- **No account-index RPC methods.** `getProgramAccounts`,
  `getTokenAccountsByOwner`, `getLargestAccounts` and `getTokenLargestAccounts`
  return "Method not found". The scenario no longer needs them to come up:
  Manifest markets sit at a canonical address (seed `mfx` + both mints'
  leading base58 characters, created by the faucet), and on the `pqc` target
  the router gets the bootstrap's pools as curated ones (discovery off).
  Teardown, PnL snapshots, the janitor and chain-watch's feature poll still
  use them and fail there.
- **SBPF v3 only.** Deploying v0–v2 programs is disabled. Raydium builds for v3
  with `cargo build-sbf --arch v3 --tools-version v1.57`.
- **Orca needs a current build.** The pinned snapshot (e528dd23: Anchor 0.29,
  solana-program 1.17) deploys, but every CPI fails with "Instruction
  references an unknown account <funder>" (`MissingAccount`), with Ed25519
  and ML-DSA funders alike. Upstream main (Anchor 0.32.1, solana-program
  2.2.1) works; patch `declare_id!`, `pinocchio/constants/address.rs`
  (`WHIRLPOOL_PROGRAM_ID`) and the localnet `ADMINS` in `auth/admin.rs`.
  `orca_whirlpools_client` 2.0.2 talks to it unchanged.
- **`getBlock` needs `maxSupportedTransactionVersion: 2`**, else blocks with
  v2 transactions fail with -32015. A v2 transaction is identified by its
  transaction ID, the BLAKE3 hash of its message (`txid()`, shown as hex, as
  `sendTransaction` and `getSignaturesForAddress` return it). The JSON
  encoding of `getBlock` lists the whole ML-DSA signature (base58, 5099
  characters) in `signatures[0]` instead, so chain-watch reads `full` blocks
  as base64 and computes the ID (`mtm_chain::transaction_id`).
- **No vote transactions** in edgenet blocks (`tx_vote` stays 0).
- **No Metaplex** token metadata program: run the token bootstrap with
  `SCENARIO_SKIP_METADATA=1`. The Memo program is deployed.

First full run (2026-12-18, `config/scenario-pqc.toml`): bootstrap (mints,
Orca and Raydium configs, the canonical Manifest market, three pools, wallet
funding) and then makers, two takers, the arb makers and the searcher all
ran with ML-DSA payers and owners. Over ~3000 slots chain-watch saw 45 of
our transactions, all successful (swaps routed through all three venues,
Manifest order replacement, arb cycles), at 5000 lamports per signature (ML-DSA or Ed25519 alike) plus the takers' priority fee (`priorityFee` in the TransactionConfig).

Still to check: v2 fees against `getFeeForMessage`, longer runs, and teardown
(needs `getProgramAccounts`).

## TODO before production

Secrets (skipped for the first integration run):

- new Doppler configs with ML-DSA values (`scenario keygen`) for
  `KEYPAIR_FAUCET`, `KEYPAIR_TOKEN_{MINT,FREEZE,METADATA}_AUTHORITY`, and the
  matching `PUBKEY_FAUCET` (the janitor build bakes it in);
- `PUBKEY_TOKEN_*_MINT` re-derived from the new faucet
  (`scenario tokens --addresses`);
- `KEYPAIR_PROGRAM_AUTHORITY` and the program-ID keypairs stay Ed25519.
