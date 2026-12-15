# HiveDEX

A minimal, auditable, **zero-admin-key** Layer-2 token, AMM liquidity pool, and native Hive L1 HIVE/HBD orderbook protocol written in Rust.

- **Single binary (`hivedexd`):** Hive L1 block indexer + embedded ACID DB (`redb`) + public HTTP API (`axum`). No MongoDB, no Postgres.
- **No mutable contracts / no pause switch:** All rules are deterministic compiled Rust using `U256` integer math.
- **Verifiable consensus:** Rolling Blake3 `state_root` every block + full-state `checkpoint_root` every 1,000 blocks.
- **Zero-custody L1 HIVE/HBD trading:** Native claim-lock orderbook settles directly on Hive L1 `transfer` ops.
- **Low-Friction Anti-Spam Token Launches:** `1.000 HIVE` symbol reservation (`hivedex:reserve:<SYMBOL>` → `@hive-swap-fees`) batched with `token.create` in one atomic tx — stops zero-cost squatting without heavy fees or complex reward machinery.
- **Native Token Staking & Delegation:** Optional immutable cooldown unstaking (`1h–28d`), instant staking, delegation without ownership transfer, and `GET /v1/stakers/{symbol}` snapshots (zero protocol inflation).
- **Sustainable LP + Frontend Split:** AMM pools (`25` / `50` / `100` bps, pool ID `<A>:<B>:<fee_bps>`) split fees 50/50 between LPs and `fee_to` (or 100% to LPs when unreferred).
- **Public Reference RPC:** `https://rpc.hive-swap.com`

See [SPEC.md](./SPEC.md) for the complete protocol specification.

## Quickstart (Run Your Own Node in 60 Seconds)

```bash
cp Caddyfile.example Caddyfile
# Edit Caddyfile with your domain for automatic HTTPS (or leave :80 for HTTP)
# Light community node (default: 7-day rolling tx/event history + 5m/15m/1h/4h/1d candles + daily compaction)
HIVEDEX_GENESIS_BLOCK=112532337 docker compose up -d --build

# Or Full Archive Mode (keep 100% of events, tx results, and all candle timeframes since genesis_block)
HIVEDEX_GENESIS_BLOCK=112532337 HIVEDEX_HISTORY_DAYS=0 docker compose up -d --build
curl http://localhost/v1/status
```

## Optional: Automated Vault Peg-Out Worker (`l1_backed` operators)

`hivedexd` itself is **100% keyless and read-only**. If you operate an `l1_backed` peg vault (such as `WHIVE` or `WHBD`) and want automated peg-out fulfillment alongside your indexer, add these variables to `.env` and start the opt-in `vault` profile:

```env
VAULT_SYMBOL=WHIVE
VAULT_ACCOUNT=your-vault-account
VAULT_ACTIVE_KEY=5J...
VAULT_MAX_SINGLE_PAYOUT=100.000
VAULT_DAILY_CAP=500.000
VAULT_DRY_RUN=false
```

```bash
docker compose --profile vault up -d --build
```

Built-in safety rails: polls only your local LIB-synced `hivedexd` (`blocks_behind <= 10`), persists a local `paid_burns.json` idempotency ledger, cross-checks live Hive account history before broadcasting (prevents double-pays), and holds withdrawals above `VAULT_MAX_SINGLE_PAYOUT` or `VAULT_DAILY_CAP` for manual Keychain approval on `/vaults`.

## Development

```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

## License

Dual-licensed under [MIT](./LICENSE-MIT) or [Apache-2.0](./LICENSE-APACHE).
