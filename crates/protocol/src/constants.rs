//! Protocol-wide immutable consensus constants for HiveDEX v1.

pub const PROTOCOL_ID: &str = "hivedex";
pub const PROTOCOL_VERSION: &str = "1.0.0";

/// Hive's native burn account.
pub const NULL_ACCOUNT: &str = "null";

/// Maximum custom_json UTF-8 byte length accepted by the protocol.
pub const MAX_PAYLOAD_BYTES: usize = 8_192;

/// Maximum optional memo byte length on L2 ops.
pub const MAX_MEMO_BYTES: usize = 256;

/// Token symbol reservation fee: 50.000 HIVE (precision 3 = 50_000 raw units).
pub const SYMBOL_RESERVE_HIVE_RAW: u128 = 50_000;

/// How many Hive blocks a symbol reservation remains valid before expiring (~50 min).
pub const RESERVATION_TTL_BLOCKS: u64 = 1_000;

/// Maximum token decimal precision.
pub const MAX_TOKEN_PRECISION: u8 = 8;

/// Hive L1 HIVE/HBD precision (always 3 decimals).
pub const HIVE_L1_PRECISION: u8 = 3;

/// Maximum raw token supply (10^27) so any `u128 * u128` fits comfortably in `U256`.
pub const MAX_SUPPLY_CAP: u128 = 1_000_000_000_000_000_000_000_000_000;

/// Maximum withdraw fee for `l1_backed` vault tokens (1.00% = 100 bps).
pub const MAX_VAULT_WITHDRAW_FEE_BPS: u16 = 100;

/// Uniswap v2 minimum LP liquidity permanently locked to `@null` on pool creation.
pub const MINIMUM_LIQUIDITY: u128 = 1_000;

/// Allowed AMM pool total fee tiers in basis points (10 = 0.10%, 50 = 0.50%, 100 = 1.00%).
/// Split 50/50 between LPs and `fee_to` on hop 0 (or 100% to LPs when unreferred).
pub const ALLOWED_FEE_TIERS: [u16; 3] = [10, 50, 100];

/// Basis-point denominator (100% = 10_000 bps).
pub const BPS_DENOM: u128 = 10_000;

/// Maximum swap route hops in a single atomic `pool.swap` op.
pub const MAX_SWAP_HOPS: usize = 3;

/// Minimum L1 order fill amount (1.000 HIVE or 1.000 HBD = 1_000 raw units).
pub const DEFAULT_MIN_FILL_L1: u128 = 1_000;

/// Anti-griefing L1 burn required to claim an order (0.001 HIVE or 0.001 HBD = 1 raw unit).
pub const CLAIM_BURN_RAW: u128 = 1;

/// Exclusive reservation window for an L1 order claim (60 Hive blocks ≈ 3 minutes).
pub const CLAIM_WINDOW_BLOCKS: u64 = 60;

/// Frontend referrer fee on settled L1 order fills (0.25% = 25 bps).
pub const ORDER_FILL_REFERRER_BPS: u16 = 25;

/// Blocks per indexer reward / heartbeat epoch (1_200 blocks ≈ 1 hour).
pub const EPOCH_BLOCKS: u64 = 1_200;

/// Rolling window of Hive L1 `block.witness` headers for Sybil-proof indexer eligibility (14 days).
pub const WITNESS_LOOKBACK_BLOCKS: u64 = 403_200;

/// Rolling heartbeat window in epochs (7 days = 168 hours).
pub const HEARTBEAT_WINDOW_EPOCHS: u64 = 168;

/// Minimum valid heartbeats in the rolling 7-day window before earning rewards (24 hours).
pub const HEARTBEAT_MIN_EPOCHS: u64 = 24;

/// Maximum block lag accepted for a `node.heartbeat` state_root proof.
pub const HEARTBEAT_MAX_AGE_BLOCKS: u64 = 100;

/// Full-state checkpoint root interval in blocks.
pub const CHECKPOINT_INTERVAL: u64 = 1_000;

/// Maximum RPC URL length in `node.heartbeat`.
pub const MAX_RPC_URL_BYTES: usize = 256;
