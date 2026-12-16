<div align="center">

<img src="https://www.hive-swap.com/swap-token.png" alt="HiveDEX" width="84" />

# HiveDEX

**Zero-custody Native Layer-1 HIVE DEX, Tokens, Staking & HP Fair Launches — written in Rust.**

[![Live App](https://img.shields.io/badge/App-hive--swap.com-E31337?style=for-the-badge&logo=hive-blockchain&logoColor=white)](https://www.hive-swap.com)
[![Docs](https://img.shields.io/badge/Docs-Read%20the%20Guide-18181b?style=for-the-badge&logo=readthedocs&logoColor=white)](https://www.hive-swap.com/docs)
[![Rust](https://img.shields.io/badge/Rust-100%25%20Workspace-dea584?style=for-the-badge&logo=rust&logoColor=000)](https://www.rust-lang.org)
[![Discord](https://img.shields.io/badge/Discord-Join-5865F2?style=for-the-badge&logo=discord&logoColor=white)](https://discord.gg/H5sZuCP9Fy)
[![CI](https://img.shields.io/github/actions/workflow/status/CryptoGnome/hivedex/ci.yml?branch=main&style=for-the-badge&label=CI)](https://github.com/CryptoGnome/hivedex/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/License-MIT%20%2F%20Apache--2.0-22c55e?style=for-the-badge)](./LICENSE-MIT)

[Live App](https://www.hive-swap.com) · [Full Documentation](https://www.hive-swap.com/docs) · [Public RPC](https://rpc.hive-swap.com/v1/status) · [Nodes & Solvers](https://www.hive-swap.com/nodes) · [AI Agent Runbook (`llms.txt`)](https://www.hive-swap.com/llms-full.txt)

</div>

---

- **100% Zero Custody:** No wrapped HIVE, no central vaults, no admin keys — every trade settles directly in native Hive L1 `HIVE`.
- **Single Lightweight Binary (`hivedexd`):** ~15 MiB runtime RAM, embedded `redb`, deterministic Blake3 `state_root` every block, HTTP + WebSocket (`/v1/ws`) RPC.
- **HP Delegation Fair Launches & Staking:** Zero-custody Hive Power delegation emissions (`Flat` / `Decay` / `Halving`), immutable unstake cooldowns, and O(1) staker reward pools.
- **Self-Hosted Rust Market Maker (`hivedex-mm`):** 10-level geometric ladders, Avellaneda-Stoikov skew, 1-click solver fills, and TWAP buyback worker.

## Quickstart

```bash
git clone https://github.com/CryptoGnome/hivedex.git && cd hivedex
cp Caddyfile.example Caddyfile
HIVEDEX_GENESIS_BLOCK=112549930 docker compose up -d --build
```

`112549930` (mainnet genesis) is also the default for `docker compose` and `hivedexd`; `HIVEDEX_GENESIS_BLOCK=0` is for local development only (it starts at the current LIB and will not match mainnet state).

### Node operators: node rewards

Set `HIVEDEX_OPERATOR_ACCOUNT` (or `--operator-account`) to the Hive account that broadcasts `node.announce` for your node, or the node will not earn node rewards:

```bash
HIVEDEX_OPERATOR_ACCOUNT=youraccount docker compose up -d
```

To automate the 24h `node.heartbeat` directly inside `hivedexd` (opt-in; keyless by default), put your account's **Posting-only** WIF key in a `0400` file under `./secrets/posting_key` and set `HIVEDEX_POSTING_KEY_FILE=/run/secrets/posting_key`. At startup, `hivedexd` checks Hive L1 `get_accounts` and refuses to start if the key has Active or Owner authority; when synced, it broadcasts `node.heartbeat` automatically every 7,200 blocks (~6h).

The reward bot sends each announced node a proof-of-indexing challenge: `GET /v1/challenge?operator=<account>&nonce=<64 hex>&block=<checkpoint>`. The answer is a hash of the operator, a fresh random nonce, the checkpoint block and a private digest that a node only has if it computed that checkpoint from the full state itself; the digest is never served. Your public port answers only for your own `HIVEDEX_OPERATOR_ACCOUNT` (403 otherwise), so a proxy cannot borrow another node's answers. `GET /v1/challenge/checkpoints` lists the checkpoints (every 1,000 blocks, last 3 kept) your node can answer for; after restarting from an older database it has none until the next checkpoint. A bot that checks nodes must point `HIVEDEX_RPC_URL` at its own node's internal listener (`HIVEDEX_INTERNAL_BIND`), which answers for any operator, and automatically pauses node rewards if a quorum of staked peers disagrees with the local node's `state_root`.

### Operational security & upgrades

- **SSH-signed releases & bot isolation:** Release tags (`vX.Y.Z`) are SSH-signed and verified against `deploy/allowed_signers` in CI and against an out-of-repo pinned copy (`~/hivedex-deploy/allowed_signers`) in `deploy/hivedex-update.sh`. Unattended timer runs update `hivedexd` only; hot-key bots (`mm-bot`, `buyback-bot`) require a manual `--include-bots` run after review.
- **Key files & auto-refunds:** `hivedex-mm` supports `MM_ACTIVE_KEY_FILE` (`0400`/`0600` read-only mounted secret files under `/run/secrets/`) so keys never appear in `.env` or `docker inspect`, and automatically refunds buyers who send unmatched `hivedex:fill:<claim_id>` HIVE transfers (`MM_AUTO_REFUND_FAILED_FILLS=true`).
- **Deterministic usage rewards:** `GET /v1/leaderboard/usage` computes fee-backed HIVE volume directly from on-chain swap events on every `hivedexd` node (default input for the 5% usage reward share).
- **Upgrade notice policy:** Planned consensus upgrades require at least **72 hours (~86,400 Hive blocks)** of lead time between the signed release tag and activation block (see [CONTRIBUTING.md](./CONTRIBUTING.md) and [SPEC.md](./SPEC.md)).

> Full node requirements, archive mode, market maker setup, protocol schemas, and SDK guides live at **[hive-swap.com/docs](https://www.hive-swap.com/docs)**.

## Contributing, Security & License

[Contributing & Forking Guide](./CONTRIBUTING.md) · [Security Policy](./SECURITY.md) · [Code of Conduct](./CODE_OF_CONDUCT.md) · Dual-licensed under [MIT](./LICENSE-MIT) or [Apache-2.0](./LICENSE-APACHE).
