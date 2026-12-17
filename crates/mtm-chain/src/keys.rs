//! Signing keys.
//!
//! Long-lived identities (the faucet, authorities, makers, takers, bots) are
//! ML-DSA-44 [`Identity`]s ([SIMD-0759]): the secret is a 32-byte seed, and
//! the address is the System Program derived address of the public key, so
//! it is off-curve and has no Ed25519 key. Throwaway accounts a program
//! insists on as signers (position mints, pool vaults) stay Ed25519
//! [`Keypair`]s: their signature costs 65 bytes in a v2 transaction, against
//! 3734 for an ML-DSA-44 one.
//!
//! An identity is written as `ml-dsa-44:<seed as 64 hex digits>`, in an
//! environment variable or a file (`keys/`, gitignored).
//!
//! [SIMD-0759]: https://github.com/solana-foundation/solana-improvement-documents/pull/759

use std::fmt;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, bail, ensure};
use solana_keypair::Keypair;
use solana_ml_dsa_keypair::{MlDsa44Keypair, SEED_BYTES};
use solana_pubkey::Pubkey;
use solana_signer::{Signer, SignerError};
use solana_typed_signature::{SignatureScheme, TypedSignatures, TypedSigner};
use zeroize::Zeroizing;

/// Prefix of an encoded [`Identity`].
pub const IDENTITY_PREFIX: &str = "ml-dsa-44:";

/// Wire bytes one signer adds to a v2 transaction's signature section.
pub fn signature_wire_bytes(address: &Pubkey) -> usize {
    signer_scheme(address).prefixed_len()
}

/// The scheme an address signs with: Ed25519 addresses are on the curve,
/// typed-signer addresses never are.
pub fn signer_scheme(address: &Pubkey) -> SignatureScheme {
    if address.is_on_curve() {
        SignatureScheme::Ed25519
    } else {
        SignatureScheme::MlDsa44
    }
}

/// A transaction signer of either scheme that can name its address.
///
/// [`TypedSigner`] covers signing; this adds an infallible address (both
/// key types know theirs) so call sites need not handle an error that
/// cannot happen, and makes `dyn TxSigner` shareable across tasks.
pub trait TxSigner: TypedSigner + Send + Sync {
    fn pubkey(&self) -> Pubkey;
}

impl TxSigner for Keypair {
    fn pubkey(&self) -> Pubkey {
        Signer::pubkey(self)
    }
}

/// Read-only clients hold one in place of a wallet; signing fails.
impl TxSigner for solana_signer::null_signer::NullSigner {
    fn pubkey(&self) -> Pubkey {
        Signer::pubkey(self)
    }
}

impl TxSigner for Identity {
    fn pubkey(&self) -> Pubkey {
        Identity::pubkey(self)
    }
}

/// An ML-DSA-44 identity. Cheap to clone (the expanded key is shared).
#[derive(Clone)]
pub struct Identity(Arc<MlDsa44Keypair>);

impl Identity {
    /// A fresh identity from the operating system's random number generator.
    pub fn generate() -> Self {
        Self(Arc::new(MlDsa44Keypair::new()))
    }

    pub fn from_seed(seed: &[u8; SEED_BYTES]) -> Self {
        Self(Arc::new(MlDsa44Keypair::from_seed(seed)))
    }

    pub fn pubkey(&self) -> Pubkey {
        self.0.address()
    }

    pub fn seed(&self) -> &[u8; SEED_BYTES] {
        self.0.seed()
    }

    /// `ml-dsa-44:<hex seed>`: the secret. Never log it.
    pub fn encode(&self) -> String {
        let mut encoded = String::with_capacity(IDENTITY_PREFIX.len() + 2 * SEED_BYTES);
        encoded.push_str(IDENTITY_PREFIX);
        for byte in self.seed() {
            use std::fmt::Write;
            let _ = write!(encoded, "{byte:02x}");
        }
        encoded
    }

    /// Parses [`Self::encode`]'s format. Surrounding whitespace is ignored.
    pub fn decode(encoded: &str) -> anyhow::Result<Self> {
        let encoded = encoded.trim();
        let Some(hex) = encoded.strip_prefix(IDENTITY_PREFIX) else {
            if encoded.starts_with('[') {
                bail!(
                    "this is an Ed25519 keypair (JSON byte array); identities are ML-DSA-44 \
                     (`{IDENTITY_PREFIX}<hex seed>`, from `scenario keygen`)"
                );
            }
            bail!("an identity is `{IDENTITY_PREFIX}<64 hex digits>`");
        };
        ensure!(
            hex.len() == 2 * SEED_BYTES,
            "an ML-DSA-44 seed is {SEED_BYTES} bytes ({} hex digits), got {} digits",
            2 * SEED_BYTES,
            hex.len()
        );
        let mut seed = Zeroizing::new([0u8; SEED_BYTES]);
        for (index, byte) in seed.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&hex[2 * index..2 * index + 2], 16)
                .context("the seed must be hex")?;
        }
        Ok(Self::from_seed(&seed))
    }
}

impl TypedSigner for Identity {
    fn try_address(&self) -> Result<Pubkey, SignerError> {
        Ok(self.pubkey())
    }

    fn try_sign_typed(
        &self,
        message: &[u8],
        signatures: &mut TypedSignatures,
    ) -> Result<(), SignerError> {
        self.0.try_sign_typed(message, signatures)
    }
}

impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Identity").field(&self.pubkey()).finish()
    }
}

/// Reads an identity from `name` in the environment.
pub fn identity_from_env(name: &str) -> anyhow::Result<Identity> {
    let value =
        std::env::var(name).with_context(|| format!("environment variable {name} is unset"))?;
    Identity::decode(&value).with_context(|| format!("{name} is not a valid identity"))
}

pub fn load(path: impl AsRef<Path>) -> anyhow::Result<Identity> {
    let path = path.as_ref();
    let encoded = std::fs::read_to_string(path)
        .with_context(|| format!("reading identity {}", path.display()))?;
    Identity::decode(&encoded).with_context(|| format!("parsing identity {}", path.display()))
}

/// Generate and persist a new identity (mode 0600 on Unix). Refuses to
/// overwrite an existing file.
pub fn generate(path: impl AsRef<Path>) -> anyhow::Result<Identity> {
    let path = path.as_ref();
    ensure!(!path.exists(), "refusing to overwrite {}", path.display());
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let identity = Identity::generate();
    write_secret(path, &identity.encode())
        .with_context(|| format!("writing identity {}", path.display()))?;
    Ok(identity)
}

fn write_secret(path: &Path, contents: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(contents.as_bytes())?;
    file.write_all(b"\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_round_trips_and_is_off_curve() {
        let identity = Identity::from_seed(&[7; SEED_BYTES]);
        let decoded = Identity::decode(&format!("  {}\n", identity.encode())).expect("decodes");
        assert_eq!(decoded.pubkey(), identity.pubkey());
        assert!(!identity.pubkey().is_on_curve());
        assert_eq!(signer_scheme(&identity.pubkey()), SignatureScheme::MlDsa44);
        assert_eq!(signature_wire_bytes(&identity.pubkey()), 3734);
        assert_eq!(signature_wire_bytes(&Signer::pubkey(&Keypair::new())), 65);
    }

    #[test]
    fn decode_rejects_other_formats() {
        let ed25519 = format!("{:?}", Keypair::new().to_bytes().to_vec());
        assert!(
            Identity::decode(&ed25519)
                .expect_err("ed25519")
                .to_string()
                .contains("Ed25519")
        );
        assert!(Identity::decode("ml-dsa-44:abcd").is_err());
        assert!(Identity::decode(&format!("ml-dsa-44:{}", "zz".repeat(32))).is_err());
    }

    #[test]
    fn generate_refuses_to_overwrite() {
        let dir = std::env::temp_dir().join(format!("mtm-keys-{}", std::process::id()));
        let path = dir.join("id");
        let _ = std::fs::remove_dir_all(&dir);
        let identity = generate(&path).expect("generates");
        assert_eq!(load(&path).expect("loads").pubkey(), identity.pubkey());
        assert!(generate(&path).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
