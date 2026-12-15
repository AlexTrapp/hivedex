import fs from 'node:fs';
import path from 'node:path';
import { Client, PrivateKey } from '@hiveio/dhive';

// ---------------------------------------------------------------------------
// Configuration (from environment)
// ---------------------------------------------------------------------------
const HIVEDEX_RPC_URL = (process.env.HIVEDEX_RPC_URL || 'http://hivedexd:8080').replace(/\/+$/, '');
const HIVE_API_NODES = (
  process.env.HIVE_API_NODES ||
  'https://api.hive.blog,https://api.deathwing.me,https://api.openhive.network'
)
  .split(',')
  .map((s) => s.trim())
  .filter(Boolean);

const VAULT_SYMBOLS = (process.env.VAULT_SYMBOL || '')
  .split(',')
  .map((s) => s.trim().toUpperCase())
  .filter(Boolean);
const VAULT_ACCOUNT = (process.env.VAULT_ACCOUNT || '').trim().toLowerCase();
const VAULT_ACTIVE_KEY = (process.env.VAULT_ACTIVE_KEY || '').trim();
const POLL_MS = Math.max(2000, Number(process.env.VAULT_POLL_MS || '5000'));
const MAX_BLOCKS_BEHIND = Math.max(0, Number(process.env.VAULT_MAX_BLOCKS_BEHIND || '10'));
const DRY_RUN = String(process.env.VAULT_DRY_RUN || 'false').toLowerCase() === 'true';
const STATE_DIR = process.env.VAULT_STATE_DIR || '/vault-state';

function parseL1ToRaw(decimalStr, fallbackRaw) {
  if (!decimalStr || !decimalStr.trim()) return fallbackRaw;
  const s = decimalStr.trim();
  if (!/^\d+(\.\d{1,3})?$/.test(s)) {
    throw new Error(`Invalid HIVE/HBD decimal cap: "${decimalStr}"`);
  }
  const [whole, frac = ''] = s.split('.');
  return BigInt(whole + frac.padEnd(3, '0'));
}

function formatRaw3(raw) {
  const n = BigInt(raw);
  const s = n.toString().padStart(4, '0');
  return `${s.slice(0, s.length - 3)}.${s.slice(s.length - 3)}`;
}

// Default safety circuit breakers: 100.000 per single payout, 500.000 per UTC day (0 = unlimited)
const MAX_SINGLE_RAW = parseL1ToRaw(process.env.VAULT_MAX_SINGLE_PAYOUT, 100_000n);
const DAILY_CAP_RAW = parseL1ToRaw(process.env.VAULT_DAILY_CAP, 500_000n);

if (VAULT_SYMBOLS.length === 0 || !VAULT_ACCOUNT) {
  console.error(
    '[vault-payout] Missing required env vars: VAULT_SYMBOL (e.g. WHIVE) and VAULT_ACCOUNT (e.g. my-vault). Exiting.',
  );
  process.exit(1);
}
if (!DRY_RUN && !VAULT_ACTIVE_KEY) {
  console.error(
    '[vault-payout] Missing VAULT_ACTIVE_KEY (set VAULT_DRY_RUN=true to test without broadcasting). Exiting.',
  );
  process.exit(1);
}

const hive = new Client(HIVE_API_NODES, { timeout: 10_000 });
const activeKey = !DRY_RUN ? PrivateKey.fromString(VAULT_ACTIVE_KEY) : null;

// ---------------------------------------------------------------------------
// Persistent idempotency ledger (prevents double-pays across restarts)
// ---------------------------------------------------------------------------
fs.mkdirSync(STATE_DIR, { recursive: true });
const STATE_FILE = path.join(STATE_DIR, 'paid_burns.json');

function loadState() {
  try {
    const raw = fs.readFileSync(STATE_FILE, 'utf8');
    const parsed = JSON.parse(raw);
    return {
      paid: parsed.paid && typeof parsed.paid === 'object' ? parsed.paid : {},
      daily: parsed.daily && typeof parsed.daily === 'object' ? parsed.daily : {},
    };
  } catch {
    return { paid: {}, daily: {} };
  }
}

function saveState(state) {
  const tmp = `${STATE_FILE}.tmp`;
  fs.writeFileSync(tmp, JSON.stringify(state, null, 2));
  fs.renameSync(tmp, STATE_FILE);
}

const state = loadState();

function todayKey(symbol) {
  const day = new Date().toISOString().slice(0, 10);
  return `${day}:${symbol}`;
}

async function fetchJson(url) {
  const res = await fetch(url, {
    headers: { Accept: 'application/json' },
    signal: AbortSignal.timeout(8_000),
  });
  const body = await res.json();
  if (!res.ok || body.ok === false) {
    throw new Error(body.error?.message || `HTTP ${res.status}`);
  }
  return body;
}

/**
 * Belt-and-suspenders live Hive L1 history check:
 * ensures `hivedex:withdraw:<burn_id>` was not already sent from VAULT_ACCOUNT
 * even if the local state file was deleted or migrated.
 */
async function alreadySentOnHiveL1(burnId, toAccount, amountStr) {
  const memo = `hivedex:withdraw:${burnId}`;
  try {
    const history = await hive.database.getAccountHistory(VAULT_ACCOUNT, -1, 100);
    for (const [, entry] of history) {
      const [opType, opData] = entry.op || [];
      if (
        opType === 'transfer' &&
        opData?.from === VAULT_ACCOUNT &&
        opData?.to === toAccount &&
        opData?.amount === amountStr &&
        opData?.memo === memo
      ) {
        return entry.trx_id || 'on-chain';
      }
    }
  } catch (err) {
    // Fail CLOSED: if we cannot verify Hive history, pause rather than risk a double-pay
    throw new Error(`Hive history verification failed: ${err instanceof Error ? err.message : String(err)}`);
  }
  return null;
}

async function processTick() {
  // 1. Verify local indexer is synced to LIB
  const status = await fetchJson(`${HIVEDEX_RPC_URL}/v1/status`);
  if (typeof status.blocks_behind !== 'number' || status.blocks_behind > MAX_BLOCKS_BEHIND) {
    console.warn(
      `[vault-payout] Pausing: local hivedexd is ${status.blocks_behind} blocks behind LIB (limit ${MAX_BLOCKS_BEHIND}).`,
    );
    return;
  }

  // 2. Verify on-chain vault ownership
  const { vaults = [] } = await fetchJson(`${HIVEDEX_RPC_URL}/v1/vaults`);
  const vaultBySym = new Map(vaults.map((v) => [v.vault.symbol, v]));

  for (const sym of VAULT_SYMBOLS) {
    const info = vaultBySym.get(sym);
    if (!info) {
      console.warn(`[vault-payout] Vault ${sym} not found on indexer yet — waiting.`);
      continue;
    }
    if (info.vault.vault_account !== VAULT_ACCOUNT) {
      console.error(
        `[vault-payout] Vault ${sym} belongs to @${info.vault.vault_account}, not @${VAULT_ACCOUNT}. Skipping.`,
      );
      continue;
    }

    // 3. Fetch pending withdrawals for this symbol
    const { withdrawals = [] } = await fetchJson(
      `${HIVEDEX_RPC_URL}/v1/vaults/${encodeURIComponent(sym)}/withdrawals?limit=100`,
    );
    const pending = withdrawals
      .filter((w) => w.status === 'pending')
      .sort((a, b) => a.burn_id - b.burn_id);

    for (const w of pending) {
      const burnKey = `${sym}:${w.burn_id}`;
      if (state.paid[burnKey]) {
        continue; // Already broadcast; waiting for hivedexd to index LIB confirmation
      }

      const netRaw = BigInt(w.net_l1_amount);
      if (netRaw <= 0n) continue;

      if (MAX_SINGLE_RAW > 0n && netRaw > MAX_SINGLE_RAW) {
        console.warn(
          `[vault-payout] Hold burn #${w.burn_id} (${formatRaw3(netRaw)} ${w.backing_asset} -> @${w.account}): exceeds VAULT_MAX_SINGLE_PAYOUT (${formatRaw3(MAX_SINGLE_RAW)}). Approve manually on /vaults.`,
        );
        continue;
      }

      const dKey = todayKey(sym);
      const spentToday = BigInt(state.daily[dKey] || '0');
      if (DAILY_CAP_RAW > 0n && spentToday + netRaw > DAILY_CAP_RAW) {
        console.warn(
          `[vault-payout] Hold burn #${w.burn_id} (${formatRaw3(netRaw)} ${w.backing_asset}): would exceed VAULT_DAILY_CAP (${formatRaw3(DAILY_CAP_RAW)}).`,
        );
        continue;
      }

      const amountStr = `${formatRaw3(netRaw)} ${w.backing_asset}`;
      const memo = `hivedex:withdraw:${w.burn_id}`;

      const existingTx = await alreadySentOnHiveL1(w.burn_id, w.account, amountStr);
      if (existingTx) {
        console.log(
          `[vault-payout] Burn #${w.burn_id} already found on Hive L1 (${existingTx}); recording in local ledger.`,
        );
        state.paid[burnKey] = { txId: existingTx, at: new Date().toISOString(), amount: amountStr, to: w.account };
        saveState(state);
        continue;
      }

      if (DRY_RUN) {
        console.log(
          `[vault-payout][DRY-RUN] Would send ${amountStr} from @${VAULT_ACCOUNT} -> @${w.account} (memo: ${memo})`,
        );
        continue;
      }

      console.log(
        `[vault-payout] Paying burn #${w.burn_id}: ${amountStr} -> @${w.account} (memo: ${memo})`,
      );
      const tx = await hive.broadcast.transfer(
        {
          from: VAULT_ACCOUNT,
          to: w.account,
          amount: amountStr,
          memo,
        },
        activeKey,
      );

      state.paid[burnKey] = {
        txId: tx.id,
        at: new Date().toISOString(),
        amount: amountStr,
        to: w.account,
      };
      state.daily[dKey] = (spentToday + netRaw).toString();
      saveState(state);
      console.log(`[vault-payout] Paid burn #${w.burn_id} -> Hive tx ${tx.id}`);
    }
  }
}

console.log(
  `[vault-payout] Starting (account=@${VAULT_ACCOUNT}, symbols=${VAULT_SYMBOLS.join(',')}, rpc=${HIVEDEX_RPC_URL}, maxSingle=${formatRaw3(MAX_SINGLE_RAW)}, dailyCap=${formatRaw3(DAILY_CAP_RAW)}, dryRun=${DRY_RUN})`,
);

let running = false;
async function loop() {
  if (running) return;
  running = true;
  try {
    await processTick();
  } catch (err) {
    console.error('[vault-payout] Tick error:', err instanceof Error ? err.message : err);
  } finally {
    running = false;
  }
}

void loop();
setInterval(() => void loop(), POLL_MS);
