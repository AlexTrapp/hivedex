# HiveDEX Protocol Specification (v1)

**Protocol ID:** `hivedex`
**License:** MIT OR Apache-2.0
**Design Principle:** Zero admin keys, zero mutable smart contracts, zero custodial protocol bridge, 100% deterministic integer state machine indexed directly from Hive Layer 1 irreversible blocks.

---

## 1. Ingestion, Ordering & Authentication

- **Finality & Hash Chain:** Nodes index strictly up to Hive's `last_irreversible_block_num` (LIB), verify `block_id` 4-byte prefix matches `block_num`, and enforce continuous `block.previous == prev_block.block_id` links.
- **Ordering:** Operations are executed in canonical `(block_num, tx_idx, op_idx)` order.
- **Active-key ops (`custom_json`):**
  - `id == "hivedex"`
  - `required_auths.len() == 1` and `required_posting_auths.is_empty()`
  - `sender = required_auths[0]`
  - UTF-8 JSON payload size `<= 8192` bytes.
- **Posting-key exception (`node.heartbeat` only):**
  - `required_posting_auths.len() == 1` and `required_auths.is_empty()`
  - `sender = required_posting_auths[0]`
  - Restricted to active Hive L1 witnesses (`block.witness` within the last 14 days).
- **Hive L1 `transfer` triggers:** Parsed deterministically from native Hive L1 `transfer` operations (`from`, `to`, `amount`, `memo`).

## 2. Numeric Types & Validation

- **Amounts:** Unsigned `u128` raw base units, serialized as canonical base-10 strings in JSON (`"1000000"`, no leading zeros except `"0"`).
- **Intermediate math:** `U256` (`ruint`), zero floating-point arithmetic anywhere in consensus.
- **Token symbols:** `^[A-Z][A-Z0-9]{1,9}$` (2–10 uppercase ASCII alphanumeric chars starting with a letter). Native L1 symbols (`HIVE`, `HBD`, `VESTS`, `HP`, `STEEM`, `SBD`) are permanently reserved.
- **Token precision:** `0..=8` decimals; `max_supply` in `1..=10^27` raw units.
- **Hive L1 assets:** `HIVE` and `HBD` always have precision `3` (`1.000 HIVE` = `1_000` raw units).
- **Hive account names:** 3–16 lowercase chars (`a-z`, `0-9`, `-`, `.`, no `--`) matching Hive L1 account rules.
- **Token metadata (shared with future NFT collections):** `name <= 64B`, `description <= 280B` (no control or Unicode bidi-spoofing chars), `icon_url <= 256B` (`https://` or `ipfs://`), `website <= 256B` (`https://`), `metadata_uri <= 256B` (`https://` or `ipfs://`).

## 3. Operations & Native L1 Triggers

### 3.1 Tokens
- **Symbol Reservation (50/50 split L1 `transfer` pair):** Total `50.000 HIVE` (`50_000` raw) to prevent zero-cost squatting by reward-epoch witnesses while still funding indexers:
  1. **Burn half:** Send `25.000 HIVE` (`25_000` raw) to `@null` with memo `hivedex:reserve-burn:<SYMBOL>`.
  2. **Reward half:** Send `25.000 HIVE` (`25_000` raw) to the current epoch's deterministic **Indexer Reward Recipient** (or previous epoch's recipient within the 20-block epoch-rollover grace window, or `@null` during bootstrap) with memo `hivedex:reserve:<SYMBOL>`.
  Reserves `<SYMBOL>` for `from` for `1_000` blocks. All 3 ops (`reserve-burn`, `reserve`, `token.create`) can be batched in a single Hive L1 transaction.
- **`token.create` (`custom_json`):** Consumes sender's active reservation for `symbol`. Immutable fields: `precision`, `max_supply`, `mintable`, `mode` (`"standard"` | `"l1_backed"`), optional `initial_supply` (minted to creator; required `> 0` if `mode == "standard" && !mintable`), optional `unstake_cooldown_blocks` (`0` = staking disabled, or `1_200..=806_400` = 1h–28d).
  - If `mode == "l1_backed"`: requires `backing_asset` (`"HIVE"` | `"HBD"`), `vault_account == sender` (and `!= "null"`), `withdraw_fee_bps` (`0..=100`); forces `precision = 3`, `mintable = false`, `max_supply = MAX_SUPPLY_CAP`, `initial_supply = 0`, `unstake_cooldown_blocks = 0`.
- **`token.issue` (`custom_json`):** Issuer mints `amount` to `to` (`mode == "standard"`, `mintable == true`, `supply + amount <= max_supply`).
- **`token.renounce_mint` (`custom_json`):** Irreversibly sets `mintable = false` (rejects if already `false`).
- **`token.transfer_issuer` (`custom_json`):** Issuer transfers issuer role to `new_issuer` (setting `new_issuer = "null"` permanently locks both minting and metadata).
- **`token.transfer` (`custom_json`):** Moves `amount` of `symbol` from `sender` to `to` (`to != sender && to != "null"`, optional `memo <= 256` bytes).
- **`token.burn` (`custom_json`):** Burns `amount` of `symbol` from `sender` (optional `memo <= 256` bytes). For `l1_backed` tokens, requires `amount >= 1.000` (`1_000` raw), waives fee if `sender == vault_account` (otherwise deducts `withdraw_fee_bps` credited to `vault_account` on L2), and enqueues an indexed `WithdrawalRecord`.
- **`token.set_meta` (`custom_json`):** Issuer updates bounded XSS-safe metadata (`name`, `icon_url`, `website`, `description`, `metadata_uri`), subject to a `100`-block cooldown between updates.
- **Native Token Staking & Delegation (`unstake_cooldown_blocks > 0`, zero protocol inflation):**
  - **`token.stake`:** Instant lock from sender's liquid balance to staked balance (optional `to != "null"` stakes directly to another account).
  - **`token.unstake`:** Moves owned staked balance into an O(K) indexed cooldown queue (max `10` pending unstakes/undelegates per `(account, symbol)`); auto-releases to liquid balance at `block_num + unstake_cooldown_blocks`.
  - **`token.cancel_unstake`:** Immediately cancels a pending `unstake` (not `undelegate`) and returns tokens to staked balance.
  - **`token.delegate`:** Lends effective stake weight to `to` (`to != sender && to != "null"`) without transferring ownership (`to` cannot unstake or re-delegate it).
  - **`token.undelegate`:** Immediately removes delegated weight from `from` and places tokens in the owner's cooldown queue before returning to staked balance.
  - **Snapshot RPC:** `GET /v1/stakers/{symbol}` returns indexed effective stake (`staked + delegated_in`) for off-chain curation/governance rewards.

### 3.2 AMM Liquidity Pools (`x * y = k`)
Canonical pool ID: `<token_a>:<token_b>:<total_fee_bps>` where `token_a < token_b` lexicographically (one pool per unordered pair per fee tier, preventing 100 bps fee-tier squatting).
Allowed `total_fee_bps` tiers: `10` (0.10%), `50` (0.50%), `100` (1.00%).

- **`pool.create`:** Seeds `(amount_a, amount_b)` into a new pool. Computes `lp = isqrt(amount_a * amount_b)`. Requires `lp > 1_000`. Locks `MINIMUM_LIQUIDITY = 1_000` LP units permanently to `@null`; credits `lp - 1_000` to `sender`.
- **`pool.add_liquidity`:** Deposits optimal proportional `(used_a, used_b)` within `(amount_a_desired, amount_b_desired)` and `>= (min_a, min_b)` before `max_block`.
- **`pool.remove_liquidity`:** Burns `lp_shares` and returns proportional `(out_a, out_b) >= (min_a, min_b)` before `max_block`.
- **`pool.swap`:** Atomic 1–3 hop swap (`route`, `token_in`, `amount_in`, `min_out`, `max_block`, optional `fee_to`).
  - Per hop `i` (all `U256`):
    - `total_fee = ceil_div(amt_in * total_fee_bps, 10_000)`
    - `ref_fee = (i == 0 && fee_to is valid && fee_to != sender) ? (total_fee / 2) : 0`
    - `amt_quoted = amt_in - total_fee`
    - `amt_out = floor_div(res_out * amt_quoted, res_in + amt_quoted)`
    - `res_in' = res_in + (amt_in - ref_fee)` (LP fee `total_fee - ref_fee` stays in reserves)
    - `res_out' = res_out - amt_out`
    - If `ref_fee > 0`, credit `fee_to` with `ref_fee` in `token_in`.
  - If any hop fails or `final_out < min_out`, the entire op reverts with zero balance change and zero fee.

### 3.3 Native L1 HIVE / HBD Orderbook (Zero-Custody Claim-Lock)
- **`order.create` (`custom_json`):** Seller locks `sell_amount` of L2 `token`, asking for `want_asset` (`"HIVE"` | `"HBD"`), `want_amount` (raw L1 units), `min_fill_l1` (`>= 1_000`, default `1_000` = `1.000`, must yield `>= 1` output token), `expiry_block` (TTL `60..=864_000` blocks; max `50` simultaneous open orders per account).
- **`order.cancel` (`custom_json`):** Unlocks all unclaimed tokens remaining on `order_id` and marks order closed.
- **Claim Lock (L1 `transfer` to `@null`):** Burn `max(0.010, ceil(l1_amount * 10 / 10_000))` (at least `0.010` or `0.10%` of `l1_amount`) in `order.want_asset` to `@null` with memo `hivedex:claim:<order_id>:<l1_amount>[:<fee_to>]`. Requires `>= 30` blocks before `order.expiry_block` and forbids partial claims that strand dust `< min_fill_l1`. Reserves `token_amount = floor(l1_amount * sell_total / want_total)` exclusively for `from` until `expires_block = min(block_num + 60, order.expiry_block)`.
- **Order Fill (L1 `transfer` to `order.seller`):** Buyer sends exact `<l1_amount>` in `order.want_asset` directly to `order.seller` with memo `hivedex:fill:<claim_id>` on or before `claim.expires_block`. Atomically releases `token_amount` to `buyer` (if `fee_to` is set and `!= buyer && != seller`, credits `25 bps` of `token_amount` to `fee_to`).
- **Auto-Expiry:** Processed deterministically via O(K) indexed expiry tables (capped at `500` expiries/block) at the start of every block; expired unpaid claims return tokens to the parent order (or to `seller` if the order has expired/closed).

### 3.4 L1-Backed Vault Triggers (`mode == "l1_backed"`)
- **Auto Peg-In (L1 `transfer` to `vault_account`):** Matching `backing_asset` with memo `""`, `"hivedex:peg"`, or `"hivedex:peg:<recipient>"` mints `amount` 1:1 to recipient (or `from`) and increments `vault.tracked_l1_balance`. Memo `"hivedex:refill"` adds reserve without minting. Other memos increment `tracked_l1_balance` and emit `vault.unmatched_deposit`.
- **Withdraw Fulfilled (L1 `transfer` from `vault_account`):** Memo `"hivedex:withdraw:<burn_id>"` matching a pending withdrawal with `tr.to == withdrawal.account` and `tr.amount_raw >= withdrawal.net_l1_amount` marks it `Fulfilled` and records payout latency.
- **Solvency Watch:** Every L1 outflow from `vault_account` in `backing_asset` decrements `vault.tracked_l1_balance` (including vault-to-vault transfers). `solvent = tracked_l1_balance >= l2_supply + pending_withdrawals`.

### 3.5 Indexer Heartbeats, Discovery & Rewards
- **`node.heartbeat` (`custom_json`, posting key):** `{ "op": "node.heartbeat", "block": N, "state_root": "<hex>", "rpc_url": "https://..." }`. Restricted to active Hive L1 witnesses (`block.witness` within last 14 days). At most 1 accepted per account per epoch (`1_200` blocks ≈ 1 hour). Requires `block` within the last `100` blocks, `rpc_url` starting with `https://`, and `state_root == canonical_state_root[N]`.
- **Sybil-Proof Eligibility:** Accounts that produced `>= 1` Hive L1 block (`block.witness`) in the last `14` days (`403_200` blocks) AND posted `>= 24` valid `node.heartbeat`s in the rolling `7`-day window (`168` epochs).
- **Deterministic Epoch Recipient:** At every epoch boundary (`block_num % 1_200 == 0`), deterministically selects the epoch's recipient via `blake3(recent_21_block_ids || "hivedex-indexer-reward")` weighted by rolling 7-day valid heartbeat count, and grants a `20`-block grace window for the previous epoch's recipient. Falls back to `@null` when no indexer is eligible yet.

## 4. State Root, Pruning & Upgrades

- **Rolling `state_root`:** `blake3(prev_state_root || block_num_be || canonical_mutations_bytes)`. Historical roots are served via `GET /v1/state-root/{block}` for multi-node quorum consensus verification.
- **Full Checkpoint Root:** Every `1_000` blocks, framed streaming Blake3 over all sorted consensus tables (including `WITNESS_LAST_BLOCK` and consensus `META`).
- **History Pruning, Archive Mode & OHLCV Candles:** Non-consensus `EVENTS`, `TX_RESULTS`, and short-timeframe candles (`5m` > 7d, `15m` > 30d, `1h` > 180d; `4h` & `1d` kept forever) are pruned by default (`HIVEDEX_HISTORY_DAYS=7`) with daily `redb` compaction. Setting `HIVEDEX_HISTORY_DAYS=0` enables **Full Archive Mode** (retaining every event, tx result, and candle timeframe since `genesis_block` with zero change to `state_root` or `checkpoint_root`).
- **Upgrades:** Consensus changes activate strictly at hardcoded future Hive block heights (`block_num >= V2_ACTIVATION_BLOCK`).
