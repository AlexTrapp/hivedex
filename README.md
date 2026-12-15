# HiveDEX

A minimal, auditable, **100% zero-custody** Layer-2 token, native staking, and **Native Layer-1 HIVE** Order Book + Intent Solver protocol written in Rust.

- **Zero Wrapped HIVE / Zero Central Vaults / Zero Honeypots:** Every trade settles directly in **real Layer-1 `HIVE`** between user wallets.
- **Single binary (`hivedexd`):** Hive L1 block indexer + embedded ACID DB (`redb`) + public HTTP API (`axum`). No MongoDB, no Postgres, no private keys.
- **Verifiable consensus:** Rolling Blake3 `state_root` every block + full-state `checkpoint_root` every 1,000 blocks.
- **Two-Way Native L1 HIVE Trading:**
  - **Buy `HIVE → TOKEN`:** Anti-race Claim → Direct L1 HIVE transfer to seller on the Order Book.
  - **Sell `TOKEN → HIVE` (1-Click!):** Designated-solver `intent.sell` filled in ~3–6 seconds with real native L1 HIVE straight to your wallet (or standing limit sell order on the book).
- **Native HIVE OHLCV Candles:** Built-in `5m / 15m / 1h / 4h / 1d` candlesticks & market stats recorded from every settled HIVE trade.
- **Low-Friction Anti-Spam Token Launches:** `1.000 HIVE` symbol reservation (`hivedex:reserve:<SYMBOL>` → `@hive-swap-fees`) batched with `token.create` in one atomic tx.
- **Native Token Staking & Delegation:** Optional immutable cooldown unstaking (`1h–28d`), instant staking, delegation without ownership transfer, and `GET /v1/stakers/{symbol}` snapshots.
- **Public Reference Archive RPC:** `https://rpc.hive-swap.com`

## Quickstart (Run Your Own Indexer in 60 Seconds)

```bash
cp Caddyfile.example Caddyfile
# Light community node (7-day rolling tx/event history + daily compaction)
HIVEDEX_GENESIS_BLOCK=112543639 docker compose up -d --build

# Or Full Archive Mode (keep 100% of events, tx results, and all candle timeframes since genesis)
HIVEDEX_GENESIS_BLOCK=112543639 HIVEDEX_HISTORY_DAYS=0 docker compose up -d --build
curl http://localhost/v1/status
```

## Optional: Run Your Own Rust Market Maker / Intent Solver (`hivedex-mm`)

Token creators and traders can provide instant two-way HIVE liquidity using our native Rust `hivedex-mm` binary (~5 MiB RAM, embedded `redb` anti-double-pay ledger, exact `U256` curve math) with **only their own Hive wallet** (zero custody of anyone else's funds) — configure via `.env` or CLI flags and keep 100% of your spread:

```env
MM_ACCOUNT=your-mm-account
MM_ACTIVE_KEY=5J...
MM_TOKEN=HONEYPOT
MM_SPREAD_BPS=100
MM_VIRTUAL_HIVE=100
MM_VIRTUAL_TOKENS=100000
MM_ORDER_SELL_TOKENS=5000
MM_MAX_SINGLE_BUY_HIVE=50.000
MM_DAILY_BUY_CAP_HIVE=250.000
```

```bash
docker compose --profile mm up -d --build
# Or run natively: cargo run --release --bin hivedex-mm
```

Then announce your public HTTPS quote endpoint (`solver.announce`, free, Posting key) so HiveSwap and every other frontend auto-routes 1-click sells to your bot!

## Development

```bash
cargo test --workspace
```

## License

Dual-licensed under [MIT](./LICENSE-MIT) or [Apache-2.0](./LICENSE-APACHE).
