use hivedex_protocol::{u128_str, L1Asset, TokenMetadata, TokenMode};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenRecord {
    pub symbol: String,
    pub issuer: String,
    pub precision: u8,
    #[serde(with = "u128_str")]
    pub max_supply: u128,
    #[serde(with = "u128_str")]
    pub supply: u128,
    pub mintable: bool,
    pub mode: TokenMode,
    /// Immutable unstake/undelegate cooldown in Hive blocks (`0` = staking disabled).
    #[serde(default)]
    pub unstake_cooldown_blocks: u64,
    pub created_block: u64,
    #[serde(default)]
    pub last_meta_block: u64,
    pub metadata: TokenMetadata,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnstakeKind {
    Unstake,
    Undelegate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnstakeStatus {
    Pending,
    Completed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnstakeRecord {
    pub unstake_id: u64,
    pub kind: UnstakeKind,
    pub account: String,
    pub symbol: String,
    #[serde(with = "u128_str")]
    pub amount: u128,
    pub created_block: u64,
    pub unlock_block: u64,
    pub status: UnstakeStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StakerSummary {
    pub account: String,
    #[serde(with = "u128_str")]
    pub staked: u128,
    #[serde(with = "u128_str")]
    pub delegated_in: u128,
    #[serde(with = "u128_str")]
    pub delegated_out: u128,
    #[serde(with = "u128_str")]
    pub effective_stake: u128,
    #[serde(with = "u128_str")]
    pub pending_unstake: u128,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReservationRecord {
    pub symbol: String,
    pub reserver: String,
    pub paid_to: String,
    #[serde(with = "u128_str")]
    pub paid_hive_raw: u128,
    pub reserved_block: u64,
    pub expires_block: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolRecord {
    pub pool_id: String,
    pub token_a: String,
    pub token_b: String,
    #[serde(with = "u128_str")]
    pub reserve_a: u128,
    #[serde(with = "u128_str")]
    pub reserve_b: u128,
    #[serde(with = "u128_str")]
    pub total_lp_shares: u128,
    pub total_fee_bps: u16,
    #[serde(with = "u128_str")]
    pub cumulative_vol_a: u128,
    #[serde(with = "u128_str")]
    pub cumulative_vol_b: u128,
    #[serde(with = "u128_str")]
    pub cumulative_lp_fees_a: u128,
    #[serde(with = "u128_str")]
    pub cumulative_lp_fees_b: u128,
    pub created_block: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderStatus {
    Open,
    Filled,
    Cancelled,
    Expired,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderRecord {
    pub order_id: u64,
    pub seller: String,
    pub token: String,
    #[serde(with = "u128_str")]
    pub sell_total: u128,
    #[serde(with = "u128_str")]
    pub sell_available: u128,
    #[serde(with = "u128_str")]
    pub sell_claimed: u128,
    pub want_asset: L1Asset,
    #[serde(with = "u128_str")]
    pub want_total: u128,
    #[serde(with = "u128_str")]
    pub min_fill_l1: u128,
    pub created_block: u64,
    pub expiry_block: u64,
    pub status: OrderStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimStatus {
    Active,
    Filled,
    Expired,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimRecord {
    pub claim_id: u64,
    pub order_id: u64,
    pub buyer: String,
    pub seller: String,
    pub token: String,
    #[serde(with = "u128_str")]
    pub token_amount: u128,
    pub want_asset: L1Asset,
    #[serde(with = "u128_str")]
    pub expected_l1_amount: u128,
    pub fee_to: Option<String>,
    pub created_block: u64,
    pub expires_block: u64,
    pub status: ClaimStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultRecord {
    pub symbol: String,
    pub backing_asset: L1Asset,
    pub vault_account: String,
    pub withdraw_fee_bps: u16,
    #[serde(with = "u128_str")]
    pub tracked_l1_balance: u128,
    #[serde(with = "u128_str")]
    pub pending_withdrawals_total: u128,
    pub pending_withdrawals_count: u64,
    pub fulfilled_count: u64,
    pub total_payout_blocks: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WithdrawalStatus {
    Pending,
    Fulfilled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WithdrawalRecord {
    pub burn_id: u64,
    pub symbol: String,
    pub account: String,
    pub backing_asset: L1Asset,
    #[serde(with = "u128_str")]
    pub gross_amount: u128,
    #[serde(with = "u128_str")]
    pub fee_amount: u128,
    #[serde(with = "u128_str")]
    pub net_l1_amount: u128,
    pub memo: Option<String>,
    pub created_block: u64,
    pub fulfilled_block: Option<u64>,
    pub status: WithdrawalStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexerRecord {
    pub account: String,
    pub rpc_url: String,
    pub last_heartbeat_block: u64,
    pub last_state_root: String,
    /// Sorted epoch numbers (`block_num / EPOCH_BLOCKS`) in the rolling 7-day window.
    pub heartbeat_epochs: Vec<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RewardEpochState {
    pub epoch: u64,
    pub epoch_start_block: u64,
    pub epoch_end_block: u64,
    pub recipient: String,
    /// Previous epoch's recipient accepted during the first `EPOCH_GRACE_BLOCKS` of the new epoch.
    #[serde(default)]
    pub prev_recipient: Option<String>,
    #[serde(default)]
    pub prev_recipient_grace_until: u64,
    #[serde(with = "u128_str")]
    pub total_hive_distributed: u128,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventRecord {
    pub event_id: u64,
    pub block_num: u64,
    pub tx_id: String,
    pub op_index: u32,
    pub kind: String,
    pub actor: String,
    pub details: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TxOpResult {
    pub block_num: u64,
    pub op_index: u32,
    pub op_kind: String,
    pub ok: bool,
    pub error: Option<String>,
    pub event_ids: Vec<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeStatusSnapshot {
    pub protocol_id: String,
    pub version: String,
    pub genesis_block: u64,
    pub synced_block: u64,
    pub state_root: String,
    pub checkpoint_root: String,
    pub op_count: u64,
}

/// Non-consensus local node storage configuration.
/// Does NOT affect `state_root` or `checkpoint_root` (light nodes and archive nodes share identical consensus).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EngineConfig {
    /// Days of non-consensus `EVENTS`, `TX_RESULTS`, and short candles to retain.
    /// `0` = Full Archive Mode (keep all history & candles since `genesis_block` forever).
    /// Default = `7` days.
    pub history_days: u64,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self { history_days: 7 }
    }
}

/// Supported block-aligned OHLCV candlestick intervals (3-second Hive blocks).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CandleInterval {
    #[serde(rename = "5m")]
    M5,
    #[serde(rename = "15m")]
    M15,
    #[serde(rename = "1h")]
    H1,
    #[serde(rename = "4h")]
    H4,
    #[serde(rename = "1d")]
    D1,
}

impl CandleInterval {
    pub const ALL: [CandleInterval; 5] = [
        CandleInterval::M5,
        CandleInterval::M15,
        CandleInterval::H1,
        CandleInterval::H4,
        CandleInterval::D1,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            CandleInterval::M5 => "5m",
            CandleInterval::M15 => "15m",
            CandleInterval::H1 => "1h",
            CandleInterval::H4 => "4h",
            CandleInterval::D1 => "1d",
        }
    }

    pub fn parse_str(s: &str) -> Option<Self> {
        match s {
            "5m" => Some(CandleInterval::M5),
            "15m" => Some(CandleInterval::M15),
            "1h" => Some(CandleInterval::H1),
            "4h" => Some(CandleInterval::H4),
            "1d" => Some(CandleInterval::D1),
            _ => None,
        }
    }

    pub fn blocks(self) -> u64 {
        match self {
            CandleInterval::M5 => 100,     // 5 min
            CandleInterval::M15 => 300,    // 15 min
            CandleInterval::H1 => 1_200,   // 1 hour
            CandleInterval::H4 => 4_800,   // 4 hours
            CandleInterval::D1 => 28_800,  // 24 hours
        }
    }

    /// Retention window in blocks on light nodes (`None` = kept forever even on light nodes).
    pub fn light_retention_blocks(self) -> Option<u64> {
        match self {
            CandleInterval::M5 => Some(7 * 28_800),     // 7 days
            CandleInterval::M15 => Some(30 * 28_800),   // 30 days
            CandleInterval::H1 => Some(180 * 28_800),   // 180 days
            CandleInterval::H4 => None,                 // forever
            CandleInterval::D1 => None,                 // forever
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CandleRecord {
    pub bucket_block: u64,
    pub timestamp: String,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    #[serde(with = "u128_str")]
    pub volume_a: u128,
    #[serde(with = "u128_str")]
    pub volume_b: u128,
    pub trades: u64,
}
