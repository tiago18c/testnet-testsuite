//! `scenario tokens`: mirror mainnet tokens (decimals and Metaplex
//! metadata, zero supply) onto the target cluster.
//!
//! Mints are created with `CreateAccountWithSeed` at
//! `sha256(payer || seed || Token program)`, so no mint keypair exists or
//! signs, and the address is known before the mint is (`--addresses`). With
//! ML-DSA-44 identities a signature costs 3734 of the v2 transaction's 8192
//! bytes, so each token takes two transactions:
//!
//! 1. the payer alone: create the account and `InitializeMint2` (mint and
//!    freeze authorities set);
//! 2. the payer and the mint authority: `CreateMetadataAccountV3`, with the
//!    metadata authority as update authority but not signing (V3 lets it
//!    stay a plain account; it only marks a matching creator as verified,
//!    and no creators are copied).
//!
//! A mint whose metadata is missing (step 2 never landed) is finished on
//! the next run.

use std::path::PathBuf;

use anyhow::{Context, Result, bail, ensure};
use clap::Args;
use mtm_chain::{ChainClient, SubmissionConfig};
use mtm_dex_harness::cli::{any_signer_from_environment, identity_from_environment};
use mtm_dex_harness::spl;
use serde::Deserialize;
use serde_json::{Value, json};
use solana_instruction::{AccountMeta, Instruction};
use solana_pubkey::Pubkey;

pub const TOKEN_METADATA_PROGRAM_ID: Pubkey =
    Pubkey::from_str_const("metaqbxxUerdq28cj1RbAWkYQm3ybzjb6a8bt518x1s");
/// Metaplex `Key::MetadataV1`, the first byte of a metadata account.
const METADATA_V1_KEY: u8 = 4;
/// Size of a legacy Token mint.
const MINT_SIZE: u64 = 82;
const DEFAULT_MAINNET_RPC: &str = "https://api.mainnet-beta.solana.com";
const DEFAULT_TESTNET_RPC: &str = "https://api.testnet.solana.com";

#[derive(Debug, Args)]
pub struct TokensArgs {
    /// Create the tokens; without it, print what would be created.
    #[arg(long)]
    apply: bool,
    /// Leave tokens whose mint already exists (after checking its
    /// authorities, and finishing its metadata when missing) instead of
    /// failing.
    #[arg(long)]
    skip_existing: bool,
    /// Print `<pubkeyEnv>=<mint address>` per token and exit: the addresses
    /// are derived from the payer, so this needs no network.
    #[arg(long)]
    addresses: bool,
    /// Create mints without Metaplex metadata (clusters without the
    /// program); mainnet is then read for decimals only.
    #[arg(long)]
    skip_metadata: bool,
    #[arg(long, default_value = "bootstrap/tokens/config.json")]
    config: PathBuf,
    #[arg(long, default_value = DEFAULT_MAINNET_RPC)]
    mainnet_rpc: String,
    #[arg(long, default_value = DEFAULT_TESTNET_RPC)]
    testnet_rpc: String,
    /// Pays for and derives every mint (ML-DSA-44 identity).
    #[arg(long, default_value = "KEYPAIR_FAUCET")]
    payer_keypair_env: String,
}

/// A token entry from the committed bootstrap configuration.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TokenConfig {
    #[serde(deserialize_with = "base58")]
    pub mainnet_pubkey: Pubkey,
    /// `CreateAccountWithSeed` seed (at most 32 bytes): with the payer it
    /// fixes the mint address.
    pub seed: String,
    /// Variable the derived address is published under (`--addresses`).
    pub pubkey_env: String,
    /// Variables holding the authorities: the mint authority signs (an
    /// identity, or an Ed25519 keypair); the other two may also be bare
    /// addresses.
    pub mint_authority: String,
    pub freeze_authority: String,
    pub metadata_authority: String,
}

fn base58<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Pubkey, D::Error> {
    let text = String::deserialize(deserializer)?;
    text.parse().map_err(serde::de::Error::custom)
}

pub fn parse_config(text: &str) -> Result<Vec<TokenConfig>> {
    let tokens: Vec<TokenConfig> = serde_json::from_str(text).context("token config")?;
    ensure!(!tokens.is_empty(), "the token config is empty");
    for (index, token) in tokens.iter().enumerate() {
        ensure!(
            !token.seed.is_empty() && token.seed.len() <= spl::MAX_SEED_LEN,
            "token {index}: the seed must be 1 to {} bytes",
            spl::MAX_SEED_LEN
        );
        if tokens[..index].iter().any(|other| other.seed == token.seed) {
            bail!("token {index}: seed {:?} is used twice", token.seed);
        }
    }
    Ok(tokens)
}

/// The mint a token's seed gives under `payer`.
pub fn mint_address(payer: &Pubkey, seed: &str) -> Result<Pubkey> {
    spl::address_with_seed(payer, seed, &spl::TOKEN_PROGRAM_ID)
        .map_err(|error| anyhow::anyhow!("deriving the mint for seed {seed:?}: {error}"))
}

pub fn metadata_address(mint: &Pubkey) -> Pubkey {
    Pubkey::find_program_address(
        &[
            b"metadata",
            TOKEN_METADATA_PROGRAM_ID.as_ref(),
            mint.as_ref(),
        ],
        &TOKEN_METADATA_PROGRAM_ID,
    )
    .0
}

pub async fn run(args: TokensArgs) -> Result<()> {
    let tokens = parse_config(
        &std::fs::read_to_string(&args.config)
            .with_context(|| format!("reading {}", args.config.display()))?,
    )?;
    let payer = identity_from_environment(&args.payer_keypair_env)?;
    if args.addresses {
        for token in &tokens {
            println!(
                "{}={}",
                token.pubkey_env,
                mint_address(&payer.pubkey(), &token.seed)?
            );
        }
        return Ok(());
    }
    let testnet = ChainClient::new(&args.testnet_rpc, "confirmed")?;
    let mainnet = ChainClient::new(&args.mainnet_rpc, "confirmed")?;
    for token in &tokens {
        let report = deploy(&args, &testnet, &mainnet, &payer, token).await?;
        println!("{}", serde_json::to_string(&report)?);
    }
    Ok(())
}

/// What a token's mint and metadata on the target are.
enum Existing {
    Absent,
    /// The mint exists; `metadata` tells whether its metadata does too.
    Mint {
        metadata: bool,
    },
}

async fn deploy(
    args: &TokensArgs,
    testnet: &ChainClient,
    mainnet: &ChainClient,
    payer: &mtm_chain::Identity,
    token: &TokenConfig,
) -> Result<Value> {
    let mint_authority = any_signer_from_environment(&token.mint_authority)?;
    let freeze_authority = mtm_scenario::pubkey_from_env(&token.freeze_authority)?;
    let metadata_authority = mtm_scenario::pubkey_from_env(&token.metadata_authority)?;
    let mint = mint_address(&payer.pubkey(), &token.seed)?;
    let metadata = metadata_address(&mint);

    // Target first: with every mint present, `--skip-existing` finishes
    // without touching mainnet.
    let existing = {
        let accounts = testnet
            .rpc()
            .get_multiple_accounts(&[mint, metadata])
            .await
            .context("reading the target mint")?;
        match accounts.first().cloned().flatten() {
            None => Existing::Absent,
            Some(account) => {
                verify_existing_mint(
                    &mint,
                    account.owner,
                    &account.data,
                    &mint_authority.pubkey(),
                    &freeze_authority,
                )?;
                Existing::Mint {
                    metadata: accounts.get(1).cloned().flatten().is_some(),
                }
            }
        }
    };
    let needs_metadata = !args.skip_metadata;
    match existing {
        Existing::Mint { .. } if !args.skip_existing => bail!(
            "target mint {mint} already exists; refusing to overwrite it (pass --skip-existing \
             to leave it)"
        ),
        Existing::Mint { metadata: true } => {
            return Ok(json!({ "action": "skip-existing", "mint": mint.to_string() }));
        }
        Existing::Mint { metadata: false } if !needs_metadata => {
            return Ok(json!({ "action": "skip-existing", "mint": mint.to_string() }));
        }
        _ => {}
    }

    let source = mainnet
        .rpc()
        .get_multiple_accounts(&[
            token.mainnet_pubkey,
            metadata_address(&token.mainnet_pubkey),
        ])
        .await
        .context("reading the mainnet mint")?;
    let source_mint = source
        .first()
        .cloned()
        .flatten()
        .with_context(|| format!("mainnet mint {} does not exist", token.mainnet_pubkey))?;
    ensure!(
        source_mint.owner == spl::TOKEN_PROGRAM_ID,
        "mainnet mint {} is not a legacy Token mint; only those are mirrored",
        token.mainnet_pubkey
    );
    let decimals = spl::decode_mint(source_mint.owner, &source_mint.data)
        .with_context(|| format!("mainnet mint {} is malformed", token.mainnet_pubkey))?
        .decimals;
    let source_metadata = if needs_metadata {
        let account = source
            .get(1)
            .cloned()
            .flatten()
            .filter(|account| account.owner == TOKEN_METADATA_PROGRAM_ID)
            .with_context(|| {
                format!(
                    "no Metaplex metadata for mainnet mint {}",
                    token.mainnet_pubkey
                )
            })?;
        Some(decode_metadata(&account.data)?)
    } else {
        None
    };
    let rent = testnet
        .rpc()
        .get_minimum_balance_for_rent_exemption(MINT_SIZE as usize)
        .await
        .context("reading the mint rent")?;
    let mut report = json!({
        "action": if args.apply { "apply" } else { "dry-run" },
        "mainnet": { "mint": token.mainnet_pubkey.to_string(), "decimals": decimals, "metadata": source_metadata },
        "target": {
            "mint": mint.to_string(),
            "seed": token.seed,
            "metadata": source_metadata.as_ref().map(|_| metadata.to_string()),
            "mintAuthority": mint_authority.pubkey().to_string(),
            "freezeAuthority": freeze_authority.to_string(),
            "metadataAuthority": metadata_authority.to_string(),
            "payer": payer.pubkey().to_string(),
            "minimumRentLamports": rent,
            "zeroSupply": true,
        },
    });
    if !args.apply {
        return Ok(report);
    }
    let submission = SubmissionConfig {
        compute_unit_limit: 200_000,
        ..SubmissionConfig::default()
    };
    if matches!(existing, Existing::Absent) {
        let (address, create) = spl::create_account_with_seed(
            &payer.pubkey(),
            &token.seed,
            rent,
            MINT_SIZE,
            &spl::TOKEN_PROGRAM_ID,
        )
        .map_err(anyhow::Error::msg)?;
        debug_assert_eq!(address, mint);
        let initialize = initialize_mint2(
            &mint,
            decimals,
            &mint_authority.pubkey(),
            Some(&freeze_authority),
        );
        let outcome = testnet
            .submit(vec![create, initialize], payer, &[], submission)
            .await
            .with_context(|| format!("creating mint {mint}"))?;
        report["mintTransaction"] = json!(outcome.signature.to_string());
    }
    if let Some(source_metadata) = &source_metadata {
        let create = create_metadata_v3(
            &mint,
            &payer.pubkey(),
            &mint_authority.pubkey(),
            &metadata_authority,
            source_metadata,
        );
        let outcome = testnet
            .submit(vec![create], payer, &[mint_authority.as_ref()], submission)
            .await
            .with_context(|| format!("creating metadata for {mint}"))?;
        report["metadataTransaction"] = json!(outcome.signature.to_string());
    }
    report["deployed"] = json!(true);
    Ok(report)
}

/// Checks that an existing target mint is the one this config would have
/// created: a legacy Token mint with the configured authorities. Decimals
/// are not compared: that would need the mainnet read `--skip-existing`
/// avoids.
fn verify_existing_mint(
    address: &Pubkey,
    owner: Pubkey,
    data: &[u8],
    mint_authority: &Pubkey,
    freeze_authority: &Pubkey,
) -> Result<()> {
    ensure!(
        owner == spl::TOKEN_PROGRAM_ID,
        "target account {address} exists but is not a Token program mint"
    );
    let mint = spl::decode_mint(owner, data)
        .with_context(|| format!("target account {address} is not a mint"))?;
    let mut mismatches = Vec::new();
    for (label, actual, expected) in [
        ("mint authority", mint.mint_authority, mint_authority),
        ("freeze authority", mint.freeze_authority, freeze_authority),
    ] {
        if actual.as_ref() != Some(expected) {
            mismatches.push(format!(
                "{label} is {}, expected {expected}",
                actual.map_or_else(|| "none".to_owned(), |key| key.to_string())
            ));
        }
    }
    ensure!(
        mismatches.is_empty(),
        "target mint {address} does not match the config: {}",
        mismatches.join("; ")
    );
    Ok(())
}

/// Token `InitializeMint2` (no rent sysvar).
pub fn initialize_mint2(
    mint: &Pubkey,
    decimals: u8,
    mint_authority: &Pubkey,
    freeze_authority: Option<&Pubkey>,
) -> Instruction {
    let mut data = vec![20, decimals];
    data.extend_from_slice(mint_authority.as_ref());
    match freeze_authority {
        Some(key) => {
            data.push(1);
            data.extend_from_slice(key.as_ref());
        }
        None => data.push(0),
    }
    Instruction {
        program_id: spl::TOKEN_PROGRAM_ID,
        accounts: vec![AccountMeta::new(*mint, false)],
        data,
    }
}

/// Name, symbol, URI, seller fee and mutability of a Metaplex account.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceMetadata {
    pub name: String,
    pub symbol: String,
    pub uri: String,
    pub seller_fee_basis_points: u16,
    pub is_mutable: bool,
}

struct Reader<'a> {
    data: &'a [u8],
    offset: usize,
}

impl<'a> Reader<'a> {
    fn bytes(&mut self, length: usize) -> Result<&'a [u8]> {
        let end = self
            .offset
            .checked_add(length)
            .filter(|end| *end <= self.data.len())
            .context("metadata account ended unexpectedly")?;
        let bytes = &self.data[self.offset..end];
        self.offset = end;
        Ok(bytes)
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.bytes(1)?[0])
    }

    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.bytes(2)?.try_into()?))
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.bytes(4)?.try_into()?))
    }

    /// Borsh string; Metaplex pads fixed-size fields with NULs.
    fn string(&mut self) -> Result<String> {
        let length = self.u32()? as usize;
        let bytes = self.bytes(length)?;
        Ok(String::from_utf8_lossy(bytes)
            .trim_end_matches('\0')
            .to_owned())
    }
}

pub fn decode_metadata(data: &[u8]) -> Result<SourceMetadata> {
    let mut reader = Reader { data, offset: 0 };
    let key = reader.u8()?;
    ensure!(
        key == METADATA_V1_KEY,
        "not a MetadataV1 account (key byte {key}, expected {METADATA_V1_KEY})"
    );
    reader.bytes(32)?; // update authority
    reader.bytes(32)?; // mint
    let name = reader.string()?;
    let symbol = reader.string()?;
    let uri = reader.string()?;
    let seller_fee_basis_points = reader.u16()?;
    match reader.u8()? {
        0 => {}
        1 => {
            let creators = reader.u32()? as usize;
            reader.bytes(creators.checked_mul(34).context("creator count overflow")?)?;
        }
        tag => bail!("invalid creators option tag: {tag}"),
    }
    reader.u8()?; // primary sale happened
    let is_mutable = reader.u8()? == 1;
    Ok(SourceMetadata {
        name,
        symbol,
        uri,
        seller_fee_basis_points,
        is_mutable,
    })
}

fn borsh_string(out: &mut Vec<u8>, value: &str) {
    out.extend_from_slice(&(value.len() as u32).to_le_bytes());
    out.extend_from_slice(value.as_bytes());
}

/// `CreateMetadataAccountV3` with `DataV2`. Creators, collection and uses
/// are left out: V3 cannot faithfully recreate their verifications. The
/// update authority does not sign.
pub fn create_metadata_v3(
    mint: &Pubkey,
    payer: &Pubkey,
    mint_authority: &Pubkey,
    update_authority: &Pubkey,
    metadata: &SourceMetadata,
) -> Instruction {
    let mut data = vec![33];
    borsh_string(&mut data, &metadata.name);
    borsh_string(&mut data, &metadata.symbol);
    borsh_string(&mut data, &metadata.uri);
    data.extend_from_slice(&metadata.seller_fee_basis_points.to_le_bytes());
    // creators: None, collection: None, uses: None, is_mutable,
    // collection_details: None.
    data.extend_from_slice(&[0, 0, 0, u8::from(metadata.is_mutable), 0]);
    Instruction {
        program_id: TOKEN_METADATA_PROGRAM_ID,
        accounts: vec![
            AccountMeta::new(metadata_address(mint), false),
            AccountMeta::new_readonly(*mint, false),
            AccountMeta::new_readonly(*mint_authority, true),
            AccountMeta::new(*payer, true),
            AccountMeta::new_readonly(*update_authority, false),
            AccountMeta::new_readonly(spl::SYSTEM_PROGRAM_ID, false),
        ],
        data,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metadata_account(creators: Option<u32>) -> Vec<u8> {
        let mut data = vec![METADATA_V1_KEY];
        data.extend_from_slice(&[1; 32]);
        data.extend_from_slice(&[2; 32]);
        for (value, padded) in [
            ("USD Coin", 32),
            ("USDC", 10),
            ("https://x.y/usdc.json", 200),
        ] {
            let mut bytes = value.as_bytes().to_vec();
            bytes.resize(padded, 0);
            data.extend_from_slice(&(padded as u32).to_le_bytes());
            data.extend_from_slice(&bytes);
        }
        data.extend_from_slice(&250_u16.to_le_bytes());
        match creators {
            None => data.push(0),
            Some(count) => {
                data.push(1);
                data.extend_from_slice(&count.to_le_bytes());
                data.extend(std::iter::repeat_n(7, count as usize * 34));
            }
        }
        data.extend_from_slice(&[0, 1]);
        data
    }

    #[test]
    fn decodes_padded_metadata_with_and_without_creators() {
        for creators in [None, Some(2)] {
            let decoded = decode_metadata(&metadata_account(creators)).expect("decodes");
            assert_eq!(
                decoded,
                SourceMetadata {
                    name: "USD Coin".to_owned(),
                    symbol: "USDC".to_owned(),
                    uri: "https://x.y/usdc.json".to_owned(),
                    seller_fee_basis_points: 250,
                    is_mutable: true,
                }
            );
        }
        let mut wrong = metadata_account(None);
        wrong[0] = 9;
        assert!(decode_metadata(&wrong).is_err());
        assert!(decode_metadata(&metadata_account(None)[..80]).is_err());
    }

    #[test]
    fn config_rejects_bad_seeds() {
        let entry = |seed: &str| {
            format!(
                r#"{{"mainnetPubkey":"EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v","seed":"{seed}",
                "pubkeyEnv":"PUBKEY_TOKEN_USDC_MINT","mintAuthority":"A","freezeAuthority":"F",
                "metadataAuthority":"M"}}"#
            )
        };
        assert!(parse_config(&format!("[{}]", entry("mtm-token-usdc"))).is_ok());
        assert!(parse_config(&format!("[{}]", entry(&"x".repeat(33)))).is_err());
        assert!(parse_config(&format!("[{},{}]", entry("a"), entry("a"))).is_err());
        assert!(parse_config("[]").is_err());
        // The old keypair field is refused, not silently ignored.
        assert!(parse_config(r#"[{"mainnetPubkey":"EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v","seed":"a","pubkeyEnv":"P","mintAuthority":"A","freezeAuthority":"F","metadataAuthority":"M","mint":"KEYPAIR_TOKEN_USDC_MINT"}]"#).is_err());
    }

    #[test]
    fn the_committed_configs_parse() {
        for path in [
            "../../bootstrap/tokens/config.json",
            "../../bootstrap/scenario/tokens-assets.json",
        ] {
            let text = std::fs::read_to_string(path).expect(path);
            parse_config(&text).expect(path);
        }
    }

    #[test]
    fn initialize_mint2_layout() {
        let mint = Pubkey::new_unique();
        let authority = Pubkey::new_unique();
        let freeze = Pubkey::new_unique();
        let ix = initialize_mint2(&mint, 6, &authority, Some(&freeze));
        assert_eq!(ix.data.len(), 67);
        assert_eq!(&ix.data[..2], &[20, 6]);
        assert_eq!(&ix.data[2..34], authority.as_ref());
        assert_eq!(ix.data[34], 1);
        assert_eq!(initialize_mint2(&mint, 6, &authority, None).data.len(), 35);
    }

    #[test]
    fn metadata_transaction_fits_two_ml_dsa_signatures() {
        let payer = mtm_chain::Identity::from_seed(&[1; 32]).pubkey();
        let authority = mtm_chain::Identity::from_seed(&[2; 32]).pubkey();
        let mint = mint_address(&payer, "mtm-token-usdc").expect("mint");
        let metadata = SourceMetadata {
            name: "N".repeat(32),
            symbol: "S".repeat(10),
            // Metaplex's maximum URI length.
            uri: "u".repeat(200),
            seller_fee_basis_points: 0,
            is_mutable: true,
        };
        let ix = create_metadata_v3(&mint, &payer, &authority, &Pubkey::new_unique(), &metadata);
        let bytes = mtm_chain::estimate_v2_size(&payer, &[ix]).expect("estimate");
        assert!(bytes <= mtm_chain::MAX_TRANSACTION_BYTES, "{bytes}");
    }
}
