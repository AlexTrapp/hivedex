use redb::TableDefinition;

pub const META: TableDefinition<&str, &[u8]> = TableDefinition::new("meta");
pub const STATE_ROOTS: TableDefinition<u64, &[u8]> = TableDefinition::new("state_roots");
pub const TOKENS: TableDefinition<&str, &[u8]> = TableDefinition::new("tokens");
pub const RESERVE_BURNS: TableDefinition<&str, u64> = TableDefinition::new("reserve_burns");
pub const RESERVATIONS: TableDefinition<&str, &[u8]> = TableDefinition::new("reservations");
pub const BALANCES: TableDefinition<&str, u128> = TableDefinition::new("balances");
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

pub fn balance_key(account: &str, symbol: &str) -> String {
    format!("{account}:{symbol}")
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
