//! Protocol-wide immutable consensus constants for HiveDEX v1 (100% Zero-Custody Native L1 HIVE).

pub const PROTOCOL_ID: &str = "hivedex";
pub const PROTOCOL_VERSION: &str = "1.0.0";

/// Hive's native burn account.
pub const NULL_ACCOUNT: &str = "null";

/// Token creation fee destination (`50.000 HIVE` symbol reservation -> `@hive-swap.com` to help fund initial MM liquidity).
pub const TOKEN_CREATE_FEE_ACCOUNT: &str = "hive-swap.com";

/// Native L1 HIVE destination for all Fair-Launch bonding curve buys (backs automated curve-mirrored Green Bids).
pub const FAIR_LAUNCH_PROCEEDS_ACCOUNT: &str = "hive-swap.com";

/// Minimum and maximum immutable ascending staircase rungs for Fair-Launch bonding curves.
pub const MIN_FAIR_LAUNCH_RUNGS: u8 = 5;
pub const MAX_FAIR_LAUNCH_RUNGS: u8 = 20;

/// Maximum optional creator/treasury allocation on a Fair-Launch token (20.00% = 2_000 bps; 0% = 100% Fair Launch).
pub const FAIR_LAUNCH_MAX_CREATOR_BPS: u16 = 2_000;

/// Maximum price ramp multiple between first and last curve rung (`last_rung_hive <= first_rung_hive * 1000`).
pub const FAIR_LAUNCH_MAX_PRICE_MULTIPLE: u128 = 1_000;

/// Sanity ceiling per single Fair-Launch curve rung (10,000,000.000 HIVE = 10_000_000_000 raw).
pub const FAIR_LAUNCH_MAX_RUNG_HIVE_RAW: u128 = 10_000_000_000;

/// Anti-griefing order claim-lock fee destination (`max(0.010, 0.10%)` HIVE -> `@hive-swap-fees`).
pub const CLAIM_FEE_ACCOUNT: &str = "hive-swap-fees";

/// Native Hive/Steem L1 symbols permanently reserved so L2 tokens cannot impersonate them.
pub const RESERVED_SYMBOLS: &[&str] = &["HIVE", "HBD", "VESTS", "HP", "STEEM", "SBD"];

/// Maximum custom_json UTF-8 byte length accepted by the protocol.
pub const MAX_PAYLOAD_BYTES: usize = 8_192;

/// Maximum optional memo byte length on L2 ops.
pub const MAX_MEMO_BYTES: usize = 256;

/// Token metadata field UTF-8 byte caps (also shared by future NFT collection metadata).
pub const MAX_META_NAME_BYTES: usize = 64;
pub const MAX_META_DESCRIPTION_BYTES: usize = 280;
pub const MAX_META_URL_BYTES: usize = 256;

/// Token symbol reservation fee: `50.000 HIVE` (`50_000` raw) sent to `TOKEN_CREATE_FEE_ACCOUNT`
/// (`@hive-swap.com`) with memo `hivedex:reserve:<SYMBOL>`.
pub const SYMBOL_RESERVE_HIVE_RAW: u128 = 50_000;

/// How many Hive blocks a symbol reservation remains valid before expiring (~50 min).
pub const RESERVATION_TTL_BLOCKS: u64 = 1_000;

/// Maximum token decimal precision (matches Bitcoin & Hive Engine).
pub const MAX_TOKEN_PRECISION: u8 = 8;

/// Hive L1 HIVE precision (always 3 decimals).
pub const HIVE_L1_PRECISION: u8 = 3;

/// Maximum raw token supply (10^27) so any `u128 * u128` fits comfortably in `U256`.
pub const MAX_SUPPLY_CAP: u128 = 1_000_000_000_000_000_000_000_000_000;

/// Minimum and maximum unstake/undelegate cooldown window for stakeable tokens (1 hour to 28 days).
pub const MIN_UNSTAKE_COOLDOWN_BLOCKS: u64 = 1_200;
pub const MAX_UNSTAKE_COOLDOWN_BLOCKS: u64 = 806_400;

/// Maximum concurrent pending unstake/undelegate entries per `(account, symbol)` to prevent queue spam.
pub const MAX_PENDING_UNSTAKES_PER_ACCOUNT_TOKEN: u64 = 10;

/// Cooldown in blocks between `token.set_meta` updates per token (~5 min).
pub const SET_META_COOLDOWN_BLOCKS: u64 = 100;

/// Basis-point denominator (100% = 10_000 bps).
pub const BPS_DENOM: u128 = 10_000;

/// Minimum L1 HIVE sell order fill amount (1.000 HIVE = 1_000 raw units).
pub const DEFAULT_MIN_FILL_HIVE: u128 = 1_000;

/// Minimum and maximum HIVE orderbook TTL in Hive blocks (~3 minutes to ~30 days).
pub const MIN_ORDER_TTL_BLOCKS: u64 = 60;
pub const MAX_ORDER_TTL_BLOCKS: u64 = 864_000;

/// Maximum simultaneously open sell orders per `(account, token)` market (fits 10+ ladder tiers cleanly).
pub const MAX_OPEN_ORDERS_PER_ACCOUNT_TOKEN: u64 = 25;

/// Global safety ceiling on open sell orders per account across all markets combined.
pub const MAX_OPEN_ORDERS_GLOBAL_PER_ACCOUNT: u64 = 2_000;

/// Minimum L1 HIVE output on a 1-click designated-solver sell intent (0.100 HIVE = 100 raw units).
pub const MIN_INTENT_HIVE_RAW: u128 = 100;

/// Minimum and maximum TTL for 1-click sell intents (~15s to ~6 minutes).
pub const MIN_INTENT_TTL_BLOCKS: u64 = 5;
pub const MAX_INTENT_TTL_BLOCKS: u64 = 120;

/// Maximum simultaneously open sell intents per `(account, token)` market.
pub const MAX_OPEN_INTENTS_PER_ACCOUNT_TOKEN: u64 = 10;

/// Global safety ceiling on open sell intents per account across all markets combined.
pub const MAX_OPEN_INTENTS_GLOBAL_PER_ACCOUNT: u64 = 200;

/// Deterministic cap on order/claim/intent/unstake expirations processed per block.
pub const MAX_EXPIRIES_PER_BLOCK: usize = 500;

/// Anti-griefing L1 claim-lock fee to `CLAIM_FEE_ACCOUNT`: max(0.010 HIVE, 0.10% of hive_amount).
pub const MIN_CLAIM_BURN_RAW: u128 = 10;
pub const CLAIM_BURN_BPS: u16 = 10;

/// Exclusive reservation window for an L1 HIVE order claim (60 Hive blocks ≈ 3 minutes).
pub const CLAIM_WINDOW_BLOCKS: u64 = 60;

/// Minimum remaining blocks on an order required to accept a new claim (~90s).
pub const MIN_CLAIM_REMAINING_ORDER_BLOCKS: u64 = 30;

/// Frontend referrer fee on settled L1 HIVE order fills & solver sell intents (0.25% = 25 bps).
pub const TRADE_REFERRER_BPS: u16 = 25;

/// Full-state checkpoint root interval in blocks.
pub const CHECKPOINT_INTERVAL: u64 = 1_000;

/// Non-consensus history retention window for `EVENTS` and `TX_RESULTS` on light nodes (~7 days).
pub const HISTORY_RETENTION_BLOCKS: u64 = 201_600;
