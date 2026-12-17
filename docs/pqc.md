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
signatures yet: the first end-to-end run is on the cluster. Things to check
there first:

- whether `sendTransaction` echoes the index key (the client only debug-logs
  a different echo) and whether `getSignatureStatuses` accepts index keys;
- v2 fees (`getFeeForMessage` on a v2 message) against what lands;
- whether the Metaplex token metadata program is deployed (otherwise run the
  token bootstrap with `SCENARIO_SKIP_METADATA=1`);
- the DEX forks' behaviour with off-curve (ML-DSA) owners and payers.

## TODO before production

Secrets (skipped for the first integration run):

- new Doppler configs with ML-DSA values (`scenario keygen`) for
  `KEYPAIR_FAUCET`, `KEYPAIR_TOKEN_{MINT,FREEZE,METADATA}_AUTHORITY`, and the
  matching `PUBKEY_FAUCET` (the janitor build bakes it in);
- `PUBKEY_TOKEN_*_MINT` re-derived from the new faucet
  (`scenario tokens --addresses`);
- `KEYPAIR_PROGRAM_AUTHORITY` and the program-ID keypairs stay Ed25519.
