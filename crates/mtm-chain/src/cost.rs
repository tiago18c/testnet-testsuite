//! Client-side cost of each transaction we sign, for comparing signature
//! schemes (ML-DSA-44 identities here; the Ed25519 stack exports the same
//! metric names):
//!
//! - `client_tx_sign_seconds{scheme}` — compiling the message and signing it
//! - `client_tx_wire_bytes{scheme}` — serialized size
//! - `client_tx_signed_total{scheme}` — transactions signed
//! - `client_signatures_total{scheme}` — signatures made, by signer scheme
//!
//! `scheme` on the transaction metrics is `ed25519`, `ml-dsa-44`, or `mixed`
//! (both kinds of signer). Every signing site records through [`record`]:
//! [`ChainClient::submit`](crate::ChainClient::submit) (makers, bootstrap)
//! and the flow and arb services, which sign router-built transactions
//! themselves.

use std::time::Duration;

use metrics::{counter, histogram};
use solana_transaction::versioned::VersionedTransaction;
use solana_typed_signature::SignatureScheme;

/// Signatures in one transaction, by scheme.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Signatures {
    pub ed25519: usize,
    pub ml_dsa_44: usize,
}

impl Signatures {
    /// Label for the transaction as a whole.
    pub fn scheme(self) -> &'static str {
        match (self.ed25519, self.ml_dsa_44) {
            (_, 0) => "ed25519",
            (0, _) => "ml-dsa-44",
            _ => "mixed",
        }
    }
}

/// The signers of `transaction` by scheme: its first
/// `num_required_signatures` static keys, ML-DSA-44 when off-curve.
pub fn signatures(transaction: &VersionedTransaction) -> Signatures {
    let required = usize::from(transaction.message.header().num_required_signatures);
    let mut signatures = Signatures::default();
    for key in transaction
        .message
        .static_account_keys()
        .iter()
        .take(required)
    {
        match crate::keys::signer_scheme(key) {
            SignatureScheme::Ed25519 => signatures.ed25519 += 1,
            SignatureScheme::MlDsa44 => signatures.ml_dsa_44 += 1,
        }
    }
    signatures
}

/// One signed transaction: `sign` is the time to compile and sign it.
pub fn record(sign: Duration, wire_bytes: usize, signatures: Signatures) {
    let scheme = signatures.scheme();
    histogram!("client_tx_sign_seconds", "scheme" => scheme).record(sign.as_secs_f64());
    histogram!("client_tx_wire_bytes", "scheme" => scheme).record(wire_bytes as f64);
    counter!("client_tx_signed_total", "scheme" => scheme).increment(1);
    for (scheme, count) in [
        ("ed25519", signatures.ed25519),
        ("ml-dsa-44", signatures.ml_dsa_44),
    ] {
        if count > 0 {
            counter!("client_signatures_total", "scheme" => scheme).increment(count as u64);
        }
    }
}

/// [`record`] for a signed versioned transaction (flow, arb).
pub fn record_versioned(sign: Duration, transaction: &VersionedTransaction) {
    let bytes = wincode::serialized_size(transaction).unwrap_or_default() as usize;
    record(sign, bytes, signatures(transaction));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_the_transaction_by_its_signers() {
        let classic = Signatures {
            ed25519: 2,
            ml_dsa_44: 0,
        };
        assert_eq!(classic.scheme(), "ed25519");
        let mixed = Signatures {
            ed25519: 1,
            ml_dsa_44: 1,
        };
        assert_eq!(mixed.scheme(), "mixed");
        let pqc = Signatures {
            ed25519: 0,
            ml_dsa_44: 1,
        };
        assert_eq!(pqc.scheme(), "ml-dsa-44");
    }
}
