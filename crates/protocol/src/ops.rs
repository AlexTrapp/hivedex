use serde::{Deserialize, Serialize};

use crate::constants::{MAX_PAYLOAD_BYTES, MAX_RPC_URL_BYTES, PROTOCOL_ID};
use crate::types::{
    opt_u128_str, u128_str, validate_opt_memo, AccountName, CustomJsonOp, L1Asset, PoolId,
    ProtocolError, Symbol, TokenMetadata, TokenMode,
};

/// All `custom_json` operations supported by HiveDEX v1.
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
        mode: TokenMode,
        /// Optional initial supply minted directly to creator on creation (prevents bricking fixed-supply tokens).
        #[serde(default, with = "opt_u128_str")]
        initial_supply: Option<u128>,
        /// Immutable unstake/undelegate cooldown in blocks (`0` = staking disabled; or `1_200..=806_400`).
        #[serde(default)]
        unstake_cooldown_blocks: Option<u64>,
        #[serde(default)]
        backing_asset: Option<L1Asset>,
        #[serde(default)]
        vault_account: Option<AccountName>,
        #[serde(default)]
        withdraw_fee_bps: Option<u16>,
        #[serde(default)]
        metadata: Option<TokenMetadata>,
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
    #[serde(rename = "pool.create")]
    PoolCreate {
        token_a: Symbol,
        token_b: Symbol,
        #[serde(with = "u128_str")]
        amount_a: u128,
        #[serde(with = "u128_str")]
        amount_b: u128,
        total_fee_bps: u16,
    },
    #[serde(rename = "pool.add_liquidity")]
    PoolAddLiquidity {
        pool_id: PoolId,
        #[serde(with = "u128_str")]
        amount_a_desired: u128,
        #[serde(with = "u128_str")]
        amount_b_desired: u128,
        #[serde(with = "u128_str")]
        min_a: u128,
        #[serde(with = "u128_str")]
        min_b: u128,
        max_block: u64,
    },
    #[serde(rename = "pool.remove_liquidity")]
    PoolRemoveLiquidity {
        pool_id: PoolId,
        #[serde(with = "u128_str")]
        lp_shares: u128,
        #[serde(with = "u128_str")]
        min_a: u128,
        #[serde(with = "u128_str")]
        min_b: u128,
        max_block: u64,
    },
    #[serde(rename = "pool.swap")]
    PoolSwap {
        route: Vec<PoolId>,
        token_in: Symbol,
        #[serde(with = "u128_str")]
        amount_in: u128,
        #[serde(with = "u128_str")]
        min_out: u128,
        max_block: u64,
        #[serde(default)]
        fee_to: Option<AccountName>,
    },
    #[serde(rename = "order.create")]
    OrderCreate {
        token: Symbol,
        #[serde(with = "u128_str")]
        sell_amount: u128,
        want_asset: L1Asset,
        #[serde(with = "u128_str")]
        want_amount: u128,
        #[serde(default, with = "opt_u128_str")]
        min_fill_l1: Option<u128>,
        expiry_block: u64,
    },
    #[serde(rename = "order.cancel")]
    OrderCancel { order_id: u64 },
    /// Posting-key allowed heartbeat proving an indexer is synced to `state_root`.
    #[serde(rename = "node.heartbeat")]
    NodeHeartbeat {
        block: u64,
        state_root: String,
        rpc_url: String,
    },
}

/// Authenticated and parsed protocol operation extracted from a Hive `custom_json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCustomJson {
    pub sender: AccountName,
    pub used_posting_auth: bool,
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

    let (sender, used_posting_auth) =
        if cj.required_auths.len() == 1 && cj.required_posting_auths.is_empty() {
            (AccountName::parse(&cj.required_auths[0])?, false)
        } else if cj.required_posting_auths.len() == 1 && cj.required_auths.is_empty() {
            (AccountName::parse(&cj.required_posting_auths[0])?, true)
        } else {
            return Err(ProtocolError::InvalidPayload(
                "must have exactly 1 active or 1 posting authority",
            ));
        };

    let op: ProtocolOp =
        serde_json::from_str(&cj.json).map_err(|_| ProtocolError::InvalidPayload("invalid json"))?;

    // Enforce active-key-only on all value-moving ops; posting key only on `node.heartbeat`.
    match &op {
        ProtocolOp::NodeHeartbeat {
            state_root,
            rpc_url,
            ..
        } => {
            if !used_posting_auth {
                return Err(ProtocolError::InvalidPayload(
                    "node.heartbeat must use posting auth",
                ));
            }
            if state_root.len() != 64 || !state_root.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(ProtocolError::InvalidPayload("invalid state_root hex"));
            }
            if rpc_url.is_empty()
                || rpc_url.len() > MAX_RPC_URL_BYTES
                || !rpc_url.starts_with("https://")
                || rpc_url.bytes().any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
            {
                return Err(ProtocolError::InvalidPayload(
                    "rpc_url must be a valid https:// URL",
                ));
            }
        }
        _ => {
            if used_posting_auth {
                return Err(ProtocolError::InvalidPayload(
                    "financial op requires active auth",
                ));
            }
        }
    }

    // Validate bounded optional memos / metadata.
    match &op {
        ProtocolOp::TokenCreate {
            metadata: Some(m), ..
        } => m.validate()?,
        ProtocolOp::TokenSetMeta { metadata, .. } => metadata.validate()?,
        ProtocolOp::TokenIssue { memo, .. }
        | ProtocolOp::TokenTransfer { memo, .. }
        | ProtocolOp::TokenBurn { memo, .. } => validate_opt_memo(memo)?,
        _ => {}
    }

    Ok(Some(ParsedCustomJson {
        sender,
        used_posting_auth,
        op,
    }))
}

/// Deterministic memo actions triggered by native Hive L1 `transfer` ops.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum L1MemoAction {
    /// `hivedex:reserve-burn:<SYMBOL>` — 25.000 HIVE burned to `@null` (anti-squatting half)
    ReserveBurn { symbol: Symbol },
    /// `hivedex:reserve:<SYMBOL>` — 25.000 HIVE paid to current epoch indexer recipient (reward half)
    ReserveSymbol { symbol: Symbol },
    /// `hivedex:claim:<order_id>:<l1_amount_raw>[:<fee_to>]`
    ClaimOrder {
        order_id: u64,
        l1_amount: u128,
        fee_to: Option<AccountName>,
    },
    /// `hivedex:fill:<claim_id>`
    FillClaim { claim_id: u64 },
    /// `""` | `"hivedex:peg"` | `"hivedex:peg:<recipient>"` (when sent to a registered vault)
    VaultPegIn { recipient: Option<AccountName> },
    /// `"hivedex:refill"` (adds L1 reserves to a vault without minting)
    VaultRefill,
    /// `"hivedex:withdraw:<burn_id>"` (sent from a vault to mark withdrawal fulfilled)
    VaultWithdrawFulfilled { burn_id: u64 },
}

/// Parse a Hive L1 transfer memo into a protocol trigger if it uses the `hivedex:` prefix.
pub fn parse_l1_memo(memo: &str) -> Option<L1MemoAction> {
    let trimmed = memo.trim();
    if trimmed.is_empty() {
        return Some(L1MemoAction::VaultPegIn { recipient: None });
    }
    let rest = trimmed.strip_prefix("hivedex:")?;
    let parts: Vec<&str> = rest.split(':').collect();
    match parts.as_slice() {
        ["reserve-burn", sym] => Symbol::parse(sym)
            .ok()
            .map(|symbol| L1MemoAction::ReserveBurn { symbol }),
        ["reserve", sym] => Symbol::parse(sym)
            .ok()
            .map(|symbol| L1MemoAction::ReserveSymbol { symbol }),
        ["claim", oid, amt] => {
            let order_id = oid.parse::<u64>().ok()?;
            let l1_amount = amt.parse::<u128>().ok()?;
            Some(L1MemoAction::ClaimOrder {
                order_id,
                l1_amount,
                fee_to: None,
            })
        }
        ["claim", oid, amt, fee_acct] => {
            let order_id = oid.parse::<u64>().ok()?;
            let l1_amount = amt.parse::<u128>().ok()?;
            let fee_to = AccountName::parse(fee_acct).ok()?;
            Some(L1MemoAction::ClaimOrder {
                order_id,
                l1_amount,
                fee_to: Some(fee_to),
            })
        }
        ["fill", cid] => cid
            .parse::<u64>()
            .ok()
            .map(|claim_id| L1MemoAction::FillClaim { claim_id }),
        ["peg"] => Some(L1MemoAction::VaultPegIn { recipient: None }),
        ["peg", acct] => AccountName::parse(acct)
            .ok()
            .map(|r| L1MemoAction::VaultPegIn { recipient: Some(r) }),
        ["refill"] => Some(L1MemoAction::VaultRefill),
        ["withdraw", bid] => bid
            .parse::<u64>()
            .ok()
            .map(|burn_id| L1MemoAction::VaultWithdrawFulfilled { burn_id }),
        _ => None,
    }
}
