# HiveDEX

A minimal, auditable, **100% zero-custody** Layer-2 token, native staking, and **Native Layer-1 HIVE** Order Book + Intent Solver protocol written in Rust.

- **Web App & Frontend:** [https://www.hive-swap.com](https://www.hive-swap.com)
- **Full Documentation:** [https://www.hive-swap.com/docs](https://www.hive-swap.com/docs)
- **Public Reference Archive RPC:** `https://rpc.hive-swap.com`
- **Public Indexer & Solver Directory:** [https://www.hive-swap.com/nodes](https://www.hive-swap.com/nodes)

---

- **Zero Wrapped HIVE / Zero Central Vaults / Zero Custody:** Every trade settles directly in **real Layer-1 `HIVE`** between user wallets.
- **Single binary (`hivedexd`):** Hive L1 block indexer + embedded ACID DB (`redb`) + public HTTP API (`axum`). No MongoDB, no Postgres, no private keys.
- **Verifiable consensus:** Rolling Blake3 `state_root` every block + full-state `checkpoint_root` every 1,000 blocks.
- **Two-Way Native L1 HIVE Trading:**
  - **Buy `HIVE → TOKEN`:** Anti-race Claim → Direct L1 HIVE transfer to seller on the Order Book.
  - **Sell `TOKEN → HIVE` (Market or Limit):** Instant Market sells via designated-solver `intent.sell` filled in ~3–6 seconds with real native L1 HIVE straight to your wallet, or Limit sell orders on the Order Book.
- **Native HIVE OHLCV Candles:** Built-in `5m / 15m / 1h / 4h / 1d` candlesticks & market stats recorded from every settled HIVE trade.
- **Token Launches (`50.000 HIVE` → `@hive-swap.com`):** Anti-spam symbol reservation (`hivedex:reserve:<SYMBOL>`) batched with `token.create` in one atomic tx; fees help seed initial native L1 HIVE liquidity.
- **HP Delegation Fair Launches (100% Zero-Custody):** Creators can optionally attach a Holozing-style Hive Power (`VESTS`) delegation emission schedule (`1 day – 5 years`, `Flat / Decay / Halving`, `0%–20%` creator split). Delegators keep 100% of their HP in their own wallet and claim earned tokens anytime with a Posting key.
- **Native Token Staking, Delegation & O(1) Staker Yield Pool:** Optional immutable cooldown unstaking (`1h–28d`), instant staking, delegation without ownership transfer, `GET /v1/stakers/{symbol}` snapshots, and `token.distribute_stakers` / `token.claim_stake_rewards` O(1) MasterChef dividend pools.
- **Proof-of-Sync Node Heartbeats:** Community RPC nodes can broadcast `node.heartbeat` (`{ block_num, state_root }`, verified against consensus `STATE_ROOTS`) to prove live sync and qualify for node rewards.

## Quickstart (Run Your Own Indexer in 60 Seconds)

### Server Requirements (Minimum vs. Recommended)

| Resource | Minimum (Light Node) | Recommended (Public Archive RPC + `hivedex-mm`) |
| --- | --- | --- |
| **CPU** | 1 vCPU (x86_64 or ARM64) | 2–4 vCPU |
| **RAM** | 1 GB runtime (2 GB or swap if building on-box) | 4 GB+ (runtime: ~15 MiB `hivedexd` + ~15 MiB Caddy + ~5 MiB `hivedex-mm`) |
| **Storage** | 10 GB SSD (7-day rolling window + compaction < 1 GB) | 40+ GB NVMe SSD (`HIVEDEX_HISTORY_DAYS=0` Full Archive + Docker layers) |
| **Network** | 100 Mbps · TCP `80` & `443` | 500 Mbps–1 Gbps unmetered · Public HTTPS domain for Caddy TLS |
| **OS** | Linux (Debian 12 / Ubuntu 22.04+) + Docker Compose v2 | Ubuntu 24.04 LTS + Docker Compose v2 + `ufw` (22, 80, 443 only) |
| **Hardware Examples** | Raspberry Pi 4 / 5, home mini-PC, or ~$4–$6/mo VPS | ~$8–$15/mo VPS (OVH / Hetzner) or dedicated home server |

> **Home / Raspberry Pi tip:** `hivedexd` only uses **~15 MiB RAM** at runtime (and runs natively on ARM64 Raspberry Pi 4/5 or any home Linux machine). Compiling from source (`cargo build --release`) temporarily needs ~1.5–2 GB RAM, so enable a 2 GB swapfile on 1 GB boards. For home connections behind NAT, use a Cloudflare Tunnel or reverse proxy to expose HTTPS cleanly and announce your node for free at [hive-swap.com/nodes](https://www.hive-swap.com/nodes).

```bash
cp Caddyfile.example Caddyfile
# Light community node (7-day rolling tx/event history + daily compaction)
HIVEDEX_GENESIS_BLOCK=112549930 docker compose up -d --build

# Or Full Archive Mode (keep 100% of events, tx results, and all candle timeframes since genesis)
HIVEDEX_GENESIS_BLOCK=112549930 HIVEDEX_HISTORY_DAYS=0 docker compose up -d --build
curl http://localhost/v1/status
```

## Optional: Run Your Own Rust Market Maker / Limit Buy Bot (`hivedex-mm`)

Run our native Rust `hivedex-mm` binary (~8 MiB RAM, embedded `redb`, exact `U256` math) with **only your own Hive wallet** (zero custody of anyone else's funds) in **three modes**:
- **Limit-Only Mode (`MM_CURVE_ENABLED=false`):** Place and cancel exact resting **Buy Limit** orders straight from [hive-swap.com/swap](https://www.hive-swap.com/swap) using your Hive **Posting key** via Keychain — your bot displays green bids on the Order Book and auto-fills sellers 24/7 with real L1 HIVE!
- **Multi-Token 10-Level Market Maker (`mm.toml`, hot-reloaded live):** Copy `mm.toml.example` → `mm.toml` to manage dozens/hundreds of tokens from one binary with **isolated per-token HIVE budgets**, **10-level geometric Bid & Ask ladders** (`1% → 20%` configurable), **Avellaneda-Stoikov inventory skew**, **velocity/volatility dynamic spreads**, **15-minute circuit breakers**, and **smart drift-threshold repricing**.
- **Hybrid Mode (Both):** Runs custom frontend Limit Buys alongside your 10-level ladders (best bid fills first).
- **Optional TWAP Buyback & 75/10/10/5 Distribution Worker (`MM_BUYBACK_TOKEN`):** Periodically converts accumulated L1 HBD fees to HIVE, buys `1%` of liquid HIVE every 5 minutes against the cheapest Ask (with `+5%` 1h TWAP spike guard), and splits acquired tokens into `75%` permanent `token.burn`, `10%` `token.distribute_stakers`, `10%` to verified active `hivedexd` nodes weighted by stake, and `5%` to platform usage/points rewards.

```env
MM_ACCOUNT=your-mm-account
MM_ACTIVE_KEY=5J...
MM_TOKEN=PIZZA             # primary curve token (optional if MM_CURVE_ENABLED=false)
MM_TOKENS=PIZZA            # comma-separated allowed tokens for Limit Buys (or * for any)
MM_CURVE_ENABLED=true      # set false for pure Limit-Buy-Only mode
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
