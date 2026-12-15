import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';
import { Client, PrivateKey } from '@hiveio/dhive';

// ---------------------------------------------------------------------------
// Configuration (each operator uses ONLY their own Hive account & HIVE float)
// ---------------------------------------------------------------------------
const HIVEDEX_RPC_URL = (process.env.HIVEDEX_RPC_URL || 'https://rpc.hive-swap.com').replace(/\/+$/, '');
const HIVE_API_NODES = (
  process.env.HIVE_API_NODES ||
  'https://api.hive.blog,https://api.deathwing.me,https://api.openhive.network'
)
  .split(',')
  .map((s) => s.trim())
  .filter(Boolean);

const MM_ACCOUNT = (process.env.MM_ACCOUNT || '').trim().toLowerCase();
const MM_ACTIVE_KEY = (process.env.MM_ACTIVE_KEY || '').trim();
const MM_TOKEN = (process.env.MM_TOKEN || '').trim().toUpperCase();
const MM_SPREAD_BPS = Math.max(25, Math.min(2000, Number(process.env.MM_SPREAD_BPS || '100'))); // default 1.00%
const MM_VIRTUAL_HIVE = Math.max(1, Number(process.env.MM_VIRTUAL_HIVE || '100')); // virtual x*y=k HIVE depth
const MM_VIRTUAL_TOKENS = Math.max(1, Number(process.env.MM_VIRTUAL_TOKENS || '100000')); // virtual x*y=k token depth
const MM_ORDER_SELL_TOKENS = Number(process.env.MM_ORDER_SELL_TOKENS || '0'); // >0 auto-maintains a standing HIVE sell order
const MM_POLL_MS = Math.max(2000, Number(process.env.MM_POLL_MS || '3000'));
const MM_PORT = Number(process.env.MM_PORT || '8090');
const DRY_RUN = String(process.env.MM_DRY_RUN || 'false').toLowerCase() === 'true';
const STATE_DIR = process.env.MM_STATE_DIR || '/mm-state';

function parseL1ToRaw(decimalStr, fallbackRaw) {
  if (!decimalStr || !decimalStr.trim()) return fallbackRaw;
  const s = decimalStr.trim();
  if (!/^\d+(\.\d{1,3})?$/.test(s)) throw new Error(`Invalid HIVE amount: "${decimalStr}"`);
  const [whole, frac = ''] = s.split('.');
  return BigInt(whole + frac.padEnd(3, '0'));
}

function formatRaw3(raw) {
  const n = BigInt(raw);
  const s = n.toString().padStart(4, '0');
  return `${s.slice(0, s.length - 3)}.${s.slice(s.length - 3)}`;
}

const MAX_SINGLE_HIVE_RAW = parseL1ToRaw(process.env.MM_MAX_SINGLE_BUY_HIVE, 50_000n); // 50 HIVE max per intent
const DAILY_CAP_HIVE_RAW = parseL1ToRaw(process.env.MM_DAILY_BUY_CAP_HIVE, 250_000n); // 250 HIVE daily cap

if (!MM_ACCOUNT || !MM_TOKEN) {
  console.error('[mm-bot] Required env vars: MM_ACCOUNT, MM_TOKEN (and MM_ACTIVE_KEY unless MM_DRY_RUN=true)');
  process.exit(1);
}
if (!DRY_RUN && !MM_ACTIVE_KEY) {
  console.error('[mm-bot] Missing MM_ACTIVE_KEY (set MM_DRY_RUN=true to run quote/simulation mode).');
  process.exit(1);
}

const hive = new Client(HIVE_API_NODES, { timeout: 10_000 });
const activeKey = !DRY_RUN ? PrivateKey.fromString(MM_ACTIVE_KEY) : null;

fs.mkdirSync(STATE_DIR, { recursive: true });
const STATE_FILE = path.join(STATE_DIR, 'mm_state.json');

function loadState() {
  try {
    const raw = JSON.parse(fs.readFileSync(STATE_FILE, 'utf8'));
    return {
      paidIntents: raw.paidIntents || {},
      dailyHiveSpent: raw.dailyHiveSpent || {},
      virtualHive: typeof raw.virtualHive === 'number' ? raw.virtualHive : MM_VIRTUAL_HIVE,
      virtualTokens: typeof raw.virtualTokens === 'number' ? raw.virtualTokens : MM_VIRTUAL_TOKENS,
    };
  } catch {
    return {
      paidIntents: {},
      dailyHiveSpent: {},
      virtualHive: MM_VIRTUAL_HIVE,
      virtualTokens: MM_VIRTUAL_TOKENS,
    };
  }
}

function saveState() {
  const tmp = `${STATE_FILE}.tmp`;
  fs.writeFileSync(tmp, JSON.stringify(state, null, 2));
  fs.renameSync(tmp, STATE_FILE);
}

const state = loadState();
let tokenPrecision = 3;

function todayKey() {
  return new Date().toISOString().slice(0, 10);
}

/**
 * Constant-product virtual curve quote: user sells `sellAmountRaw` of MM_TOKEN, receives native L1 HIVE.
 * Spread + 0.25% frontend fee headroom applied so the MM bot stays profitable on every fill.
 */
function quoteSellTokensForHive(sellAmountRaw) {
  const sellWhole = Number(sellAmountRaw) / 10 ** tokenPrecision;
  if (!(sellWhole > 0) || !Number.isFinite(sellWhole)) return null;

  const netTokenIn = sellWhole * (1 - MM_SPREAD_BPS / 10_000);
  const k = state.virtualHive * state.virtualTokens;
  const newTokens = state.virtualTokens + netTokenIn;
  const newHive = k / newTokens;
  const hiveOut = Math.max(0, state.virtualHive - newHive);
  const hiveOutRaw = BigInt(Math.floor(hiveOut * 1000));

  if (hiveOutRaw < 100n) return null; // below 0.100 HIVE protocol min
  if (MAX_SINGLE_HIVE_RAW > 0n && hiveOutRaw > MAX_SINGLE_HIVE_RAW) return null;

  return {
    solver: MM_ACCOUNT,
    token: MM_TOKEN,
    sell_amount: String(sellAmountRaw),
    hive_out_raw: hiveOutRaw.toString(),
    hive_out: formatRaw3(hiveOutRaw),
    price_hive: hiveOut / sellWhole,
    spread_bps: MM_SPREAD_BPS,
    ttl_blocks: 20,
  };
}

async function fetchJson(url) {
  const res = await fetch(url, { headers: { Accept: 'application/json' }, signal: AbortSignal.timeout(8_000) });
  const body = await res.json();
  if (!res.ok || body.ok === false) throw new Error(body.error?.message || `HTTP ${res.status}`);
  return body;
}

async function alreadyPaidIntentOnHive(intentId, sellerAccount) {
  const memo = `hivedex:fill_intent:${intentId}`;
  const history = await hive.database.getAccountHistory(MM_ACCOUNT, -1, 100);
  for (const [, entry] of history) {
    const [opType, opData] = entry.op || [];
    if (
      opType === 'transfer' &&
      opData?.from === MM_ACCOUNT &&
      opData?.to === sellerAccount &&
      opData?.memo === memo
    ) {
      return entry.trx_id || 'on-chain';
    }
  }
  return null;
}

async function pollIntentsAndOrders() {
  const status = await fetchJson(`${HIVEDEX_RPC_URL}/v1/status`);
  if (typeof status.blocks_behind !== 'number' || status.blocks_behind > 10) {
    console.warn(`[mm-bot] Pausing: indexer ${status.blocks_behind} blocks behind LIB.`);
    return;
  }

  try {
    const tokRes = await fetchJson(`${HIVEDEX_RPC_URL}/v1/tokens/${encodeURIComponent(MM_TOKEN)}`);
    if (typeof tokRes.token?.precision === 'number') tokenPrecision = tokRes.token.precision;
  } catch {
    return;
  }

  // 1. Fill open 1-click sell intents designated to MM_ACCOUNT
  const { intents = [] } = await fetchJson(
    `${HIVEDEX_RPC_URL}/v1/intents?solver=${encodeURIComponent(MM_ACCOUNT)}&token=${encodeURIComponent(MM_TOKEN)}&status=open&limit=50`,
  );

  for (const intent of intents) {
    const key = String(intent.intent_id);
    if (state.paidIntents[key]) continue;
    if (intent.expiry_block <= status.synced_block + 2) continue; // too close to expiry

    const q = quoteSellTokensForHive(intent.sell_amount);
    const minHiveRaw = BigInt(intent.min_hive);
    if (!q || BigInt(q.hive_out_raw) < minHiveRaw) {
      console.warn(
        `[mm-bot] Skipping intent #${intent.intent_id}: min_hive=${formatRaw3(minHiveRaw)} exceeds our live bid (${q ? q.hive_out : 'none'}).`,
      );
      continue;
    }

    const spentToday = BigInt(state.dailyHiveSpent[todayKey()] || '0');
    if (DAILY_CAP_HIVE_RAW > 0n && spentToday + minHiveRaw > DAILY_CAP_HIVE_RAW) {
      console.warn(`[mm-bot] Daily HIVE cap reached (${formatRaw3(DAILY_CAP_HIVE_RAW)} HIVE). Holding intent #${intent.intent_id}.`);
      continue;
    }

    const existingTx = await alreadyPaidIntentOnHive(intent.intent_id, intent.seller);
    if (existingTx) {
      state.paidIntents[key] = { txId: existingTx, at: new Date().toISOString() };
      saveState();
      continue;
    }

    const amountStr = `${formatRaw3(minHiveRaw)} HIVE`;
    const memo = `hivedex:fill_intent:${intent.intent_id}`;

    if (DRY_RUN) {
      console.log(`[mm-bot][DRY-RUN] Would fill intent #${intent.intent_id}: send ${amountStr} -> @${intent.seller}`);
      continue;
    }

    console.log(`[mm-bot] Filling intent #${intent.intent_id}: ${amountStr} -> @${intent.seller}`);
    const tx = await hive.broadcast.transfer(
      { from: MM_ACCOUNT, to: intent.seller, amount: amountStr, memo },
      activeKey,
    );
    state.paidIntents[key] = { txId: tx.id, at: new Date().toISOString(), amount: amountStr, to: intent.seller };
    state.dailyHiveSpent[todayKey()] = (spentToday + minHiveRaw).toString();
    // Advance virtual curve reserves
    const sellWhole = Number(intent.sell_amount) / 10 ** tokenPrecision;
    state.virtualTokens += sellWhole;
    state.virtualHive = Math.max(1, state.virtualHive - Number(minHiveRaw) / 1000);
    saveState();
    console.log(`[mm-bot] Filled intent #${intent.intent_id} -> Hive tx ${tx.id}`);
  }

  // 2. Optional: keep a standing Sell Order on the HIVE Order Book so buyers always have liquidity
  if (MM_ORDER_SELL_TOKENS > 0 && !DRY_RUN) {
    const { orders = [] } = await fetchJson(
      `${HIVEDEX_RPC_URL}/v1/orders?token=${encodeURIComponent(MM_TOKEN)}&status=open&limit=100`,
    );
    const hasMyOrder = orders.some((o) => o.seller === MM_ACCOUNT);
    if (!hasMyOrder) {
      const balRes = await fetchJson(`${HIVEDEX_RPC_URL}/v1/balances/${encodeURIComponent(MM_ACCOUNT)}`);
      const rawBal = BigInt(balRes.balances?.[MM_TOKEN] || '0');
      const desiredRaw = BigInt(Math.floor(MM_ORDER_SELL_TOKENS * 10 ** tokenPrecision));
      if (rawBal >= desiredRaw && desiredRaw > 0n) {
        const askPrice = (state.virtualHive / state.virtualTokens) * (1 + MM_SPREAD_BPS / 10_000);
        const wantHiveRaw = BigInt(Math.max(1000, Math.ceil(MM_ORDER_SELL_TOKENS * askPrice * 1000)));
        const op = {
          op: 'order.create',
          token: MM_TOKEN,
          sell_amount: desiredRaw.toString(),
          want_hive: wantHiveRaw.toString(),
          expiry_block: status.synced_block + 28_800, // 24h standing order
        };
        const tx = await hive.broadcast.json(
          { id: 'hivedex', required_auths: [MM_ACCOUNT], required_posting_auths: [], json: JSON.stringify(op) },
          activeKey,
        );
        console.log(
          `[mm-bot] Posted standing sell order: ${MM_ORDER_SELL_TOKENS} ${MM_TOKEN} for ${formatRaw3(wantHiveRaw)} HIVE (tx ${tx.id})`,
        );
      }
    }
  }
}

// ---------------------------------------------------------------------------
// Public CORS RFQ Quote HTTP Server (for 1-click Sell quotes on HiveSwap UI)
// ---------------------------------------------------------------------------
const server = http.createServer((req, res) => {
  res.setHeader('Access-Control-Allow-Origin', '*');
  res.setHeader('Access-Control-Allow-Methods', 'GET, OPTIONS');
  res.setHeader('Access-Control-Allow-Headers', 'Content-Type, Accept');
  res.setHeader('Content-Type', 'application/json');

  if (req.method === 'OPTIONS') {
    res.writeHead(204);
    res.end();
    return;
  }

  const u = new URL(req.url || '/', `http://localhost:${MM_PORT}`);
  if (u.pathname === '/health' || u.pathname === '/') {
    const mid = state.virtualHive / state.virtualTokens;
    res.writeHead(200);
    res.end(
      JSON.stringify({
        ok: true,
        account: MM_ACCOUNT,
        token: MM_TOKEN,
        mid_price_hive: mid,
        bid_price_hive: mid * (1 - MM_SPREAD_BPS / 10_000),
        ask_price_hive: mid * (1 + MM_SPREAD_BPS / 10_000),
        spread_bps: MM_SPREAD_BPS,
        max_single_hive: formatRaw3(MAX_SINGLE_HIVE_RAW),
        dry_run: DRY_RUN,
      }),
    );
    return;
  }

  if (u.pathname === '/quote') {
    const tok = (u.searchParams.get('token') || '').toUpperCase();
    const sellAmt = (u.searchParams.get('sell_amount') || '').trim();
    if (tok !== MM_TOKEN || !/^\d+$/.test(sellAmt)) {
      res.writeHead(400);
      res.end(JSON.stringify({ ok: false, error: `Unsupported token or sell_amount (serves ${MM_TOKEN})` }));
      return;
    }
    const q = quoteSellTokensForHive(sellAmt);
    if (!q) {
      res.writeHead(400);
      res.end(JSON.stringify({ ok: false, error: 'Amount out of solver quote bounds' }));
      return;
    }
    res.writeHead(200);
    res.end(JSON.stringify({ ok: true, quote: q }));
    return;
  }

  res.writeHead(404);
  res.end(JSON.stringify({ ok: false, error: 'Not found' }));
});

server.listen(MM_PORT, '0.0.0.0', () => {
  console.log(
    `[mm-bot] Listening on :${MM_PORT} (account=@${MM_ACCOUNT}, token=${MM_TOKEN}, spread=${MM_SPREAD_BPS}bps, dryRun=${DRY_RUN})`,
  );
});

let busy = false;
async function tick() {
  if (busy) return;
  busy = true;
  try {
    await pollIntentsAndOrders();
  } catch (err) {
    console.error('[mm-bot] Poll error:', err instanceof Error ? err.message : err);
  } finally {
    busy = false;
  }
}

void tick();
setInterval(() => void tick(), MM_POLL_MS);
