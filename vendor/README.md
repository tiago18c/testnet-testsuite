# Vendored crates

Patched copies of two Agave 4.5.1 crates, wired in through `[patch.crates-io]`
in the root `Cargo.toml`. They exist only because the workspace builds against
the [transaction-v2 SDK fork](https://github.com/blueshift-gg/solana-sdk/tree/transaction-v2)
(SIMD-0759: v2 transactions with typed ML-DSA-44 signatures), in which
`VersionedTransaction::signatures` is a packed `TypedSignatures` buffer rather
than `Vec<Signature>`. Drop both once an Agave release builds against an SDK
with SIMD-0759.

Each is the crates.io 4.5.1 source with these changes and nothing else:

## solana-rpc-client 4.5.1

- `SerializableTransaction::get_signature` returns `Signature` by value instead
  of `&Signature`: for a v2 transaction it is the index key
  (`VersionedTransaction::index_key`, the BLAKE3 transaction ID followed by 32
  `0xff` bytes), which the transaction does not store. Its two callers in
  `nonblocking/rpc_client.rs` drop the dereference.
- `mock_sender.rs` echoes the index key for `sendTransaction`.
- The `solana-transaction` dependency enables `blake3` (needed for
  `index_key`).

`mtm-chain` sends with a raw `sendTransaction` and does not rely on the echo
check, so a node that answers with another identifier for v2 does not fail a
send.

## solana-vote 4.5.1

- `parse_sanitized_vote_transaction` reads the first signature as
  `tx.signature().as_ed25519()` (the SVM trait lost `signatures()`); votes are
  always Ed25519.
- `#![allow(deprecated)]` at the crate root: upstream's own Tower types warn.
