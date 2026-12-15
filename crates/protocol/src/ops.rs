use serde::{Deserialize, Serialize};

use crate::constants::{MAX_PAYLOAD_BYTES, PROTOCOL_ID};
use crate::types::{
    normalize_and_validate_node_url, opt_u128_str, u128_str, validate_opt_memo,
    validate_opt_node_field, AccountName, CustomJsonOp, ProtocolError, Symbol, TokenMetadata,
};

/// Bonding curve price progression shape for Fair-Launch staircase rungs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CurveShape {
    Linear,
    #[default]
    Convex,
}

/// Consensus configuration for atomic Fair-Launch bonding curve creation inside `token.create`.
/// Spawns `rungs` immutable, non-cancellable, non-expiring ascending Ask rungs whose L1 HIVE
/// proceeds flow to `FAIR_LAUNCH_PROCEEDS_ACCOUNT` (`@hive-swap.com`) to back live mirrored bids.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FairLaunchConfig {
    /// Number of immutable ascending curve rungs (`5..=20`).
    pub rungs: u8,
    /// Total L1 HIVE required to buy the entire first rung (`>= 1.000 HIVE` = `1_000` raw).
    #[serde(with = "u128_str")]
    pub first_rung_hive: u128,
    /// Total L1 HIVE required to buy the entire last rung (`>= first_rung_hive`, `<= 1000x`).
    #[serde(with = "u128_str")]
    pub last_rung_hive: u128,
    /// Price progression shape (`linear` or `convex`; defaults to `convex`).
    #[serde(default)]
    pub curve_shape: CurveShape,
}

/// All `custom_json` operations supported by HiveDEX v1 (100% Zero-Custody Native L1 HIVE).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op")]
pub enum ProtocolOp {
    #[serde(rename = "token.create")]
    TokenCreate {
        symbol: Symbol,
        precision: u8,
        #[serde(with = "u128_str")]
        max_supply: u128,
        mintable: bool,
        /// Optional initial supply minted directly to creator on creation (prevents bricking fixed-supply tokens;
        /// on Fair Launch tokens, capped at `0%..=20%` of `max_supply` with `0%` default).
        #[serde(default, with = "opt_u128_str")]
        initial_supply: Option<u128>,
        /// Immutable unstake/undelegate cooldown in blocks (`0` = staking disabled; or `1_200..=806_400`).
        #[serde(default)]
        unstake_cooldown_blocks: Option<u64>,
        #[serde(default)]
        metadata: Option<TokenMetadata>,
        /// Optional Fair-Launch bonding curve config (forces `mintable = false` and places remaining supply on immutable rungs).
        #[serde(default)]
        fair_launch: Option<FairLaunchConfig>,
    },
    #[serde(rename = "token.issue")]
    TokenIssue {
        symbol: Symbol,
        to: AccountName,
        #[serde(with = "u128_str")]
        amount: u128,
        #[serde(default)]
        memo: Option<String>,
    },
    #[serde(rename = "token.renounce_mint")]
    TokenRenounceMint { symbol: Symbol },
    /// Transfer issuer role to another Hive account (or `@null` to permanently freeze minting & metadata).
    #[serde(rename = "token.transfer_issuer")]
    TokenTransferIssuer {
        symbol: Symbol,
        new_issuer: AccountName,
    },
    #[serde(rename = "token.transfer")]
    TokenTransfer {
        symbol: Symbol,
        to: AccountName,
        #[serde(with = "u128_str")]
        amount: u128,
        #[serde(default)]
        memo: Option<String>,
    },
    #[serde(rename = "token.burn")]
    TokenBurn {
        symbol: Symbol,
        #[serde(with = "u128_str")]
        amount: u128,
        #[serde(default)]
        memo: Option<String>,
    },
    #[serde(rename = "token.set_meta")]
    TokenSetMeta {
        symbol: Symbol,
        metadata: TokenMetadata,
    },
    /// Lock liquid tokens into staked balance (instant; optional `to` stakes directly to another account).
    #[serde(rename = "token.stake")]
    TokenStake {
        symbol: Symbol,
        #[serde(with = "u128_str")]
        amount: u128,
        #[serde(default)]
        to: Option<AccountName>,
    },
    /// Begin cooldown unstaking from owned staked balance back to liquid balance.
    #[serde(rename = "token.unstake")]
    TokenUnstake {
        symbol: Symbol,
        #[serde(with = "u128_str")]
        amount: u128,
    },
    /// Cancel a pending unstake before `unlock_block` and return tokens immediately to staked balance.
    #[serde(rename = "token.cancel_unstake")]
    TokenCancelUnstake { unstake_id: u64 },
    /// Delegate owned staked balance weight to another Hive account without transferring ownership.
    #[serde(rename = "token.delegate")]
    TokenDelegate {
        symbol: Symbol,
        to: AccountName,
        #[serde(with = "u128_str")]
        amount: u128,
    },
    /// Remove delegated stake from `from` (enters the token's unstake cooldown before returning to owner's stake).
    #[serde(rename = "token.undelegate")]
    TokenUndelegate {
        symbol: Symbol,
        from: AccountName,
        #[serde(with = "u128_str")]
        amount: u128,
    },
    /// Post a zero-custody Token -> Native L1 HIVE sell order on the order book.
    #[serde(rename = "order.create")]
    OrderCreate {
        token: Symbol,
        #[serde(with = "u128_str")]
        sell_amount: u128,
        #[serde(with = "u128_str")]
        want_hive: u128,
        #[serde(default, with = "opt_u128_str")]
        min_fill_hive: Option<u128>,
        expiry_block: u64,
    },
    #[serde(rename = "order.cancel")]
    OrderCancel { order_id: u64 },
    /// 1-click designated-solver sell intent: locks `sell_amount` of `token` for `solver` to pay >= `min_hive` native L1 HIVE directly to sender.
    #[serde(rename = "intent.sell")]
    IntentSell {
        token: Symbol,
        #[serde(with = "u128_str")]
        sell_amount: u128,
        #[serde(with = "u128_str")]
        min_hive: u128,
        solver: AccountName,
        expiry_block: u64,
        #[serde(default)]
        fee_to: Option<AccountName>,
    },
    /// Cancel an unfilled `intent.sell` early and return escrowed tokens immediately.
    #[serde(rename = "intent.cancel")]
    IntentCancel { intent_id: u64 },
    /// Announce or update a public HiveDEX RPC / indexer endpoint (non-consensus directory; free; Active or Posting auth).
    #[serde(rename = "node.announce")]
    NodeAnnounce {
        url: String,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        region: Option<String>,
        #[serde(default)]
        archive: bool,
        #[serde(default)]
        contact: Option<String>,
    },
    /// Remove the sender's announced HiveDEX RPC / indexer endpoint (Active or Posting auth).
    #[serde(rename = "node.remove")]
    NodeRemove,
    /// Announce or update a public Market Maker / Liquidity Solver quote endpoint (non-consensus directory; free; Active or Posting auth).
    #[serde(rename = "solver.announce")]
    SolverAnnounce {
        url: String,
        /// List of token symbols this solver quotes (`1..=32` symbols).
        tokens: Vec<Symbol>,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        spread_bps: Option<u16>,
        #[serde(default)]
        contact: Option<String>,
    },
    /// Remove the sender's announced Market Maker / Solver endpoint (Active or Posting auth).
    #[serde(rename = "solver.remove")]
    SolverRemove,
}

/// Authenticated and parsed protocol operation extracted from a Hive `custom_json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCustomJson {
    pub sender: AccountName,
    pub op: ProtocolOp,
}

/// Parse and authenticate a Hive `custom_json` op according to v1 rules.
/// Returns `Ok(None)` if `custom_json.id != PROTOCOL_ID`.
pub fn parse_custom_json(cj: &CustomJsonOp) -> Result<Option<ParsedCustomJson>, ProtocolError> {
    if cj.id != PROTOCOL_ID {
        return Ok(None);
    }
    if cj.json.len() > MAX_PAYLOAD_BYTES {
        return Err(ProtocolError::InvalidPayload("payload exceeds 8192 bytes"));
    }

    let mut op: ProtocolOp =
        serde_json::from_str(&cj.json).map_err(|_| ProtocolError::InvalidPayload("invalid json"))?;

    // Directory ops (`node.*` / `solver.*`) accept either 1 Active OR 1 Posting authority
    // so operators never need to place an Active key on a server just to announce an endpoint.
    // All financial / token / order / intent / stake ops strictly require exactly 1 Active authority.
    let is_directory_op = matches!(
        op,
        ProtocolOp::NodeAnnounce { .. }
            | ProtocolOp::NodeRemove
            | ProtocolOp::SolverAnnounce { .. }
            | ProtocolOp::SolverRemove
    );
    let sender = if cj.required_auths.len() == 1 && cj.required_posting_auths.is_empty() {
        AccountName::parse(&cj.required_auths[0])?
    } else if is_directory_op
        && cj.required_auths.is_empty()
        && cj.required_posting_auths.len() == 1
    {
        AccountName::parse(&cj.required_posting_auths[0])?
    } else {
        return Err(ProtocolError::InvalidPayload(
            "must have exactly 1 active authority (posting auth is not allowed)",
        ));
    };

    // Validate bounded optional memos / metadata / directory fields.
    match &mut op {
        ProtocolOp::TokenCreate {
            metadata: Some(m), ..
        } => m.validate()?,
        ProtocolOp::TokenSetMeta { metadata, .. } => metadata.validate()?,
        ProtocolOp::TokenIssue { memo, .. }
        | ProtocolOp::TokenTransfer { memo, .. }
        | ProtocolOp::TokenBurn { memo, .. } => validate_opt_memo(memo)?,
        ProtocolOp::NodeAnnounce {
            url,
            label,
            region,
            contact,
            ..
        } => {
            *url = normalize_and_validate_node_url(url)?;
            validate_opt_node_field(label, 48)?;
            validate_opt_node_field(region, 32)?;
            validate_opt_node_field(contact, 64)?;
        }
        ProtocolOp::SolverAnnounce {
            url,
            tokens,
            label,
            spread_bps,
            contact,
        } => {
            *url = normalize_and_validate_node_url(url)?;
            if tokens.is_empty() || tokens.len() > 32 {
                return Err(ProtocolError::InvalidPayload(
                    "solver must list 1..=32 token symbols",
                ));
            }
            if let Some(bps) = spread_bps {
                if *bps > 5_000 {
                    return Err(ProtocolError::InvalidPayload(
                        "solver spread_bps must be <= 5000",
                    ));
                }
            }
            validate_opt_node_field(label, 48)?;
            validate_opt_node_field(contact, 64)?;
        }
        _ => {}
    }

    Ok(Some(ParsedCustomJson { sender, op }))
}

/// Deterministic memo actions triggered by native Hive L1 `HIVE` transfer ops.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum L1MemoAction {
    /// `hivedex:reserve:<SYMBOL>` — 50.000 HIVE token creation & symbol reservation sent to `TOKEN_CREATE_FEE_ACCOUNT` (`@hive-swap.com`)
    ReserveSymbol { symbol: Symbol },
    /// `hivedex:claim:<order_id>:<hive_raw>[:<fee_to>]` — anti-griefing lock fee sent to `CLAIM_FEE_ACCOUNT` (`@hive-swap-fees`)
    ClaimOrder {
        order_id: u64,
        hive_amount: u128,
        fee_to: Option<AccountName>,
    },
    /// `hivedex:fill:<claim_id>` — direct L1 HIVE payment from buyer to seller
    FillClaim { claim_id: u64 },
    /// `hivedex:fill_intent:<intent_id>` — direct L1 HIVE payment from designated solver to seller
    FillIntent { intent_id: u64 },
}

/// Parse a Hive L1 transfer memo into a protocol trigger if it uses the `hivedex:` prefix.
pub fn parse_l1_memo(memo: &str) -> Option<L1MemoAction> {
    let trimmed = memo.trim();
    let rest = trimmed.strip_prefix("hivedex:")?;
    let parts: Vec<&str> = rest.split(':').collect();
    match parts.as_slice() {
        ["reserve", sym] => Symbol::parse(sym)
            .ok()
            .map(|symbol| L1MemoAction::ReserveSymbol { symbol }),
        ["claim", oid, amt] => {
            let order_id = oid.parse::<u64>().ok()?;
            let hive_amount = amt.parse::<u128>().ok()?;
            Some(L1MemoAction::ClaimOrder {
                order_id,
                hive_amount,
                fee_to: None,
            })
        }
        ["claim", oid, amt, fee_acct] => {
            let order_id = oid.parse::<u64>().ok()?;
            let hive_amount = amt.parse::<u128>().ok()?;
            let fee_to = AccountName::parse(fee_acct).ok()?;
            Some(L1MemoAction::ClaimOrder {
                order_id,
                hive_amount,
                fee_to: Some(fee_to),
            })
        }
        ["fill", cid] => cid
            .parse::<u64>()
            .ok()
            .map(|claim_id| L1MemoAction::FillClaim { claim_id }),
        ["fill_intent", iid] => iid
            .parse::<u64>()
            .ok()
            .map(|intent_id| L1MemoAction::FillIntent { intent_id }),
        _ => None,
    }
}
