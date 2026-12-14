# HiveDEX Protocol Specification (v1)

**Protocol ID:** `hivedex`
**License:** MIT OR Apache-2.0
**Design Principle:** Zero admin keys, zero mutable smart contracts, zero custodial protocol bridge, 100% deterministic integer state machine indexed directly from Hive Layer 1 irreversible blocks.

---

## 1. Ingestion, Ordering & Authentication

- **Finality:** Nodes index strictly up to Hive's `last_irreversible_block_num` (LIB).
- **Ordering:** Operations are executed in canonical `(block_num, tx_idx, op_idx)` order.
- **Active-key ops (`custom_json`):**
  - `id == "hivedex"`
  - `required_auths.len() == 1` and `required_posting_auths.is_empty()`
  - `sender = required_auths[0]`
  - UTF-8 JSON payload size `<= 8192` bytes.
- **Posting-key exception (`node.heartbeat` only):**
  - `required_posting_auths.len() == 1` and `required_auths.is_empty()`
  - `sender = required_posting_auths[0]`
- **Hive L1 `transfer` triggers:** Parsed deterministically from native Hive L1 `transfer` operations (`from`, `to`, `amount`, `memo`).

## 2. Numeric Types & Validation

- **Amounts:** Unsigned `u128` raw base units, serialized as base-10 strings in JSON (`"1000000"`).
- **Intermediate math:** `U256` (`ruint`), zero floating-point arithmetic anywhere in consensus.
- **Token symbols:** `^[A-Z][A-Z0-9]{1,9}$` (2–10 uppercase ASCII alphanumeric chars starting with a letter).
- **Token precision:** `0..=8` decimals; `max_supply` in `1..=10^27` raw units.
- **Hive L1 assets:** `HIVE` and `HBD` always have precision `3` (`1.000 HIVE` = `1_000` raw units).
- **Hive account names:** 3–16 lowercase chars (`a-z`, `0-9`, `-`, `.`) matching Hive L1 account rules.

## 3. Operations & Native L1 Triggers

### 3.1 Tokens
- **Symbol Reservation (L1 `transfer`):** Send `50.000 HIVE` (`50_000` raw) to the current epoch's deterministic **Indexer Reward Recipient** (or `@null` during bootstrap before any witness indexer completes warmup) with memo `hivedex:reserve:<SYMBOL>`. Reserves `<SYMBOL>` for `from` for `1_000` blocks. Can be batched in the same Hive L1 tx as `token.create`.
- **`token.create` (`custom_json`):** Consumes sender's active reservation for `symbol`. Immutable fields: `precision`, `max_supply`, `mintable`, `mode` (`"standard"` | `"l1_backed"`).
  - If `mode == "l1_backed"`: requires `backing_asset` (`"HIVE"` | `"HBD"`), `vault_account`, `withdraw_fee_bps` (`0..=100`); forces `precision = 3`, `mintable = false`.
- **`token.issue` (`custom_json`):** Issuer mints `amount` to `to` (`mode == "standard"`, `mintable == true`, `supply + amount <= max_supply`).
- **`token.renounce_mint` (`custom_json`):** Irreversibly sets `mintable = false`.
- **`token.transfer` (`custom_json`):** Moves `amount` of `symbol` from `sender` to `to` (optional `memo <= 256` bytes).
- **`token.burn` (`custom_json`):** Burns `amount` of `symbol` from `sender` (optional `memo <= 256` bytes). For `l1_backed` tokens, deducts `withdraw_fee_bps` (credited to `vault_account` on L2) and enqueues an indexed `WithdrawalRecord { burn_id, account, symbol, net_l1_amount, memo, block_num, status: Pending }`.
- **`token.set_meta` (`custom_json`):** Issuer updates bounded display metadata (`name`, `icon_url`, `website`, `description`).

### 3.2 AMM Liquidity Pools (`x * y = k`)
Canonical pool ID: `<token_a>:<token_b>` where `token_a < token_b` lexicographically (one pool per unordered pair).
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
- **`order.create` (`custom_json`):** Seller locks `sell_amount` of L2 `token`, asking for `want_asset` (`"HIVE"` | `"HBD"`), `want_amount` (raw L1 units), `min_fill_l1` (`>= 1_000`, default `1_000` = `1.000`), `expiry_block`.
- **`order.cancel` (`custom_json`):** Unlocks all unclaimed tokens remaining on `order_id` and marks order closed.
- **Claim Lock (L1 `transfer` to `@null`):** Burn `0.001 HIVE` or `0.001 HBD` (`1` raw unit) to `@null` with memo `hivedex:claim:<order_id>:<l1_amount>[:<fee_to>]`. Reserves `token_amount = floor(l1_amount * sell_total / want_total)` exclusively for `from` until `expires_block = block_num + 60` (~3 minutes).
- **Order Fill (L1 `transfer` to `order.seller`):** Buyer sends exact `<l1_amount>` in `order.want_asset` directly to `order.seller` with memo `hivedex:fill:<claim_id>` on or before `claim.expires_block`. Atomically releases `token_amount` to `buyer` (if `fee_to` is set and `!= buyer && != seller`, credits `25 bps` of `token_amount` to `fee_to`).
- **Auto-Expiry:** Processed deterministically at the start of every block; expired unpaid claims return tokens to the parent order (or to `seller` if the order has expired/closed).

### 3.4 L1-Backed Vault Triggers (`mode == "l1_backed"`)
- **Auto Peg-In (L1 `transfer` to `vault_account`):** Matching `backing_asset` with memo `""`, `"hivedex:peg"`, or `"hivedex:peg:<recipient>"` mints `amount` 1:1 to recipient (or `from`) and increments `vault.tracked_l1_balance`. Memo `"hivedex:refill"` adds reserve without minting.
- **Withdraw Fulfilled (L1 `transfer` from `vault_account`):** Memo `"hivedex:withdraw:<burn_id>"` matching a pending withdrawal marks it `Fulfilled` and records payout latency.
- **Solvency Watch:** Every L1 outflow from `vault_account` in `backing_asset` decrements `vault.tracked_l1_balance`. `solvent = tracked_l1_balance >= l2_supply + pending_withdrawals`.

### 3.5 Indexer Heartbeats, Discovery & Rewards
- **`node.heartbeat` (`custom_json`, posting key):** `{ "op": "node.heartbeat", "block": N, "state_root": "<hex>", "rpc_url": "https://..." }`. At most 1 accepted per account per epoch (`1_200` blocks ≈ 1 hour). Requires `block` within the last `100` blocks and `state_root == canonical_state_root[N]`.
- **Sybil-Proof Eligibility:** Accounts that produced `>= 1` Hive L1 block (`block.witness`) in the last `14` days (`403_200` blocks) AND posted `>= 24` valid `node.heartbeat`s in the rolling `7`-day window (`168` epochs).
- **Deterministic Epoch Recipient:** At every epoch boundary (`block_num % 1_200 == 0`), deterministically selects the epoch's recipient via `blake3(block_id || "hivedex-indexer-reward")` weighted by rolling 7-day valid heartbeat count. Falls back to `@null` when no indexer is eligible yet.

## 4. State Root & Upgrades

- **Rolling `state_root`:** `blake3(prev_state_root || block_num_be || canonical_mutations_bytes)`.
- **Full Checkpoint Root:** Every `1_000` blocks, Blake3 over sorted table entries.
- **Upgrades:** Consensus changes activate strictly at hardcoded future Hive block heights (`block_num >= V2_ACTIVATION_BLOCK`).
