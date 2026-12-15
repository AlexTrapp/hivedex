use redb::TableDefinition;

pub const META: TableDefinition<&str, &[u8]> = TableDefinition::new("meta");
pub const STATE_ROOTS: TableDefinition<u64, &[u8]> = TableDefinition::new("state_roots");
pub const TOKENS: TableDefinition<&str, &[u8]> = TableDefinition::new("tokens");
pub const RESERVE_BURNS: TableDefinition<&str, u64> = TableDefinition::new("reserve_burns");
pub const RESERVATIONS: TableDefinition<&str, &[u8]> = TableDefinition::new("reservations");
pub const BALANCES: TableDefinition<&str, u128> = TableDefinition::new("balances");
/// Owned staked balance (excluding delegated_out and pending_unstake): `"{account}:{symbol}" -> u128`.
pub const STAKED_BALANCES: TableDefinition<&str, u128> = TableDefinition::new("staked_balances");
/// Exact delegation edge: `"{from}:{to}:{symbol}" -> u128`.
pub const DELEGATIONS: TableDefinition<&str, u128> = TableDefinition::new("delegations");
/// Aggregate delegated-out total: `"{account}:{symbol}" -> u128`.
pub const DELEGATED_OUT: TableDefinition<&str, u128> = TableDefinition::new("delegated_out");
/// Aggregate delegated-in weight: `"{account}:{symbol}" -> u128`.
pub const DELEGATED_IN: TableDefinition<&str, u128> = TableDefinition::new("delegated_in");
/// Aggregate pending unstake + undelegate total: `"{account}:{symbol}" -> u128`.
pub const PENDING_UNSTAKE_TOTALS: TableDefinition<&str, u128> =
    TableDefinition::new("pending_unstake_totals");
/// Pending/completed/cancelled unstake & undelegate records keyed by `unstake_id`.
pub const UNSTAKES: TableDefinition<u64, &[u8]> = TableDefinition::new("unstakes");
/// Secondary unlock index `(unlock_block, unstake_id) -> ()` for O(K) per-block release hooks.
pub const PENDING_UNSTAKES_BY_UNLOCK: TableDefinition<(u64, u64), ()> =
    TableDefinition::new("pending_unstakes_by_unlock");
/// Per `(account, symbol)` pending unstake/undelegate entry count (capped at 10).
pub const ACCOUNT_PENDING_UNSTAKES: TableDefinition<&str, u64> =
    TableDefinition::new("account_pending_unstakes");
/// Secondary index `(symbol, account) -> ()` for O(k) `GET /v1/stakers/{symbol}` snapshots.
pub const STAKERS_BY_SYMBOL: TableDefinition<(&str, &str), ()> =
    TableDefinition::new("stakers_by_symbol");
pub const POOLS: TableDefinition<&str, &[u8]> = TableDefinition::new("pools");
pub const LP_SHARES: TableDefinition<&str, u128> = TableDefinition::new("lp_shares");
/// Secondary index `"{account}:{pool_id}" -> shares` for O(k) `/v1/balances/{account}` lookup.
pub const LP_SHARES_BY_ACCOUNT: TableDefinition<&str, u128> =
    TableDefinition::new("lp_shares_by_account");
pub const ORDERS: TableDefinition<u64, &[u8]> = TableDefinition::new("orders");
/// Secondary expiry index `(expiry_block, order_id) -> ()` for O(K) per-block expiry hooks.
pub const OPEN_ORDERS_BY_EXPIRY: TableDefinition<(u64, u64), ()> =
    TableDefinition::new("open_orders_by_expiry");
/// Per-account open order counter for enforcing `MAX_OPEN_ORDERS_PER_ACCOUNT`.
pub const ACCOUNT_OPEN_ORDERS: TableDefinition<&str, u64> =
    TableDefinition::new("account_open_orders");
pub const CLAIMS: TableDefinition<u64, &[u8]> = TableDefinition::new("claims");
/// Secondary expiry index `(expires_block, claim_id) -> ()` for O(K) per-block claim expiry.
pub const ACTIVE_CLAIMS_BY_EXPIRY: TableDefinition<(u64, u64), ()> =
    TableDefinition::new("active_claims_by_expiry");
pub const VAULTS: TableDefinition<&str, &[u8]> = TableDefinition::new("vaults");
pub const VAULT_BY_ACCOUNT: TableDefinition<&str, &str> = TableDefinition::new("vault_by_account");
pub const WITHDRAWALS: TableDefinition<u64, &[u8]> = TableDefinition::new("withdrawals");
pub const WITNESS_LAST_BLOCK: TableDefinition<&str, u64> = TableDefinition::new("witness_last_block");
pub const INDEXERS: TableDefinition<&str, &[u8]> = TableDefinition::new("indexers");
pub const EVENTS: TableDefinition<u64, &[u8]> = TableDefinition::new("events");
/// Secondary block index `(block_num, event_id) -> ()` for rolling 7-day history pruning.
pub const EVENTS_BY_BLOCK: TableDefinition<(u64, u64), ()> =
    TableDefinition::new("events_by_block");
pub const TX_RESULTS: TableDefinition<&str, &[u8]> = TableDefinition::new("tx_results");
/// Secondary block index `(block_num, tx_id) -> ()` for rolling 7-day history pruning.
pub const TX_RESULTS_BY_BLOCK: TableDefinition<(u64, &str), ()> =
    TableDefinition::new("tx_results_by_block");
/// Non-consensus local OHLCV candlesticks keyed by `(pool_id, interval, bucket_block) -> CandleRecord JSON`.
pub const CANDLES: TableDefinition<(&str, &str, u64), &[u8]> = TableDefinition::new("candles");
/// Secondary index `(interval, bucket_block, pool_id) -> ()` for O(K) short-candle pruning.
pub const CANDLES_BY_BUCKET: TableDefinition<(&str, u64, &str), ()> =
    TableDefinition::new("candles_by_bucket");

pub fn balance_key(account: &str, symbol: &str) -> String {
    format!("{account}:{symbol}")
}

pub fn delegation_key(from: &str, to: &str, symbol: &str) -> String {
    format!("{from}:{to}:{symbol}")
}

pub fn lp_key(pool_id: &str, account: &str) -> String {
    format!("{pool_id}:{account}")
}

pub fn lp_by_account_key(account: &str, pool_id: &str) -> String {
    format!("{account}:{pool_id}")
}

pub fn vault_account_key(vault_account: &str, asset: &str) -> String {
    format!("{vault_account}:{asset}")
}

pub fn reserve_burn_key(account: &str, symbol: &str) -> String {
    format!("{account}:{symbol}")
}
