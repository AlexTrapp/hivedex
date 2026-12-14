use redb::TableDefinition;

pub const META: TableDefinition<&str, &[u8]> = TableDefinition::new("meta");
pub const STATE_ROOTS: TableDefinition<u64, &[u8]> = TableDefinition::new("state_roots");
pub const TOKENS: TableDefinition<&str, &[u8]> = TableDefinition::new("tokens");
pub const RESERVATIONS: TableDefinition<&str, &[u8]> = TableDefinition::new("reservations");
pub const BALANCES: TableDefinition<&str, u128> = TableDefinition::new("balances");
pub const POOLS: TableDefinition<&str, &[u8]> = TableDefinition::new("pools");
pub const LP_SHARES: TableDefinition<&str, u128> = TableDefinition::new("lp_shares");
pub const ORDERS: TableDefinition<u64, &[u8]> = TableDefinition::new("orders");
pub const CLAIMS: TableDefinition<u64, &[u8]> = TableDefinition::new("claims");
pub const VAULTS: TableDefinition<&str, &[u8]> = TableDefinition::new("vaults");
pub const VAULT_BY_ACCOUNT: TableDefinition<&str, &str> = TableDefinition::new("vault_by_account");
pub const WITHDRAWALS: TableDefinition<u64, &[u8]> = TableDefinition::new("withdrawals");
pub const WITNESS_LAST_BLOCK: TableDefinition<&str, u64> = TableDefinition::new("witness_last_block");
pub const INDEXERS: TableDefinition<&str, &[u8]> = TableDefinition::new("indexers");
pub const EVENTS: TableDefinition<u64, &[u8]> = TableDefinition::new("events");
pub const TX_RESULTS: TableDefinition<&str, &[u8]> = TableDefinition::new("tx_results");

pub fn balance_key(account: &str, symbol: &str) -> String {
    format!("{account}:{symbol}")
}

pub fn lp_key(pool_id: &str, account: &str) -> String {
    format!("{pool_id}:{account}")
}

pub fn vault_account_key(vault_account: &str, asset: &str) -> String {
    format!("{vault_account}:{asset}")
}
