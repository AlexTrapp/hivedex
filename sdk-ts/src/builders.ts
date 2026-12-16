import {
  BatchRecipientInput,
  HIVEDEX_CLAIM_BURN_BPS,
  HIVEDEX_CLAIM_FEE_ACCOUNT,
  HIVEDEX_MAX_BATCH_RECIPIENTS,
  HIVEDEX_MAX_MEMO_BYTES,
  HIVEDEX_MAX_PARTNER_FEE_BPS,
  HIVEDEX_MAX_PAYLOAD_BYTES,
  HIVEDEX_MAX_UNSTAKE_COOLDOWN_BLOCKS,
  HIVEDEX_MIN_CLAIM_BURN_RAW,
  HIVEDEX_MIN_ORDER_HIVE_RAW,
  HIVEDEX_MIN_UNSTAKE_COOLDOWN_BLOCKS,
  HIVEDEX_PROTOCOL_ID,
  HIVEDEX_RESERVE_HIVE_RAW,
  HIVEDEX_RESERVED_SYMBOLS,
  HIVEDEX_TOKEN_CREATE_FEE_ACCOUNT,
  HiveCustomJsonTuple,
  HiveOpTuple,
  HiveTransferTuple,
  L1Asset,
  TokenMetadata,
} from './types.js';

const MAX_U128 = BigInt('340282366920938463463374607431768211455');
const SYMBOL_RE = /^[A-Z][A-Z0-9]{1,9}$/;
const HIVE_ACCOUNT_LABEL_RE = /^[a-z][a-z0-9-]*[a-z0-9]$/;

export function assertValidPrecision(precision: number): void {
  if (!Number.isInteger(precision) || precision < 0 || precision > 8) {
    throw new Error(`Precision must be an integer between 0 and 8, got: ${precision}`);
  }
}

export function assertValidSymbol(symbol: string): string {
  const sym = symbol.trim().toUpperCase();
  if (!SYMBOL_RE.test(sym)) {
    throw new Error(`Invalid HiveDEX token symbol: "${symbol}"`);
  }
  if ((HIVEDEX_RESERVED_SYMBOLS as readonly string[]).includes(sym)) {
    throw new Error(`Reserved native Hive symbol cannot be registered: "${sym}"`);
  }
  return sym;
}

export function assertValidHiveAccount(account: string): string {
  const acct = account.trim().toLowerCase();
  if (acct.length < 3 || acct.length > 16) {
    throw new Error(`Invalid Hive account name: "${account}"`);
  }
  for (const label of acct.split('.')) {
    if (label.length < 3 || !HIVE_ACCOUNT_LABEL_RE.test(label) || label.includes('--')) {
      throw new Error(`Invalid Hive account name: "${account}"`);
    }
  }
  return acct;
}

function parseU128(raw: string | bigint, label = 'amount'): bigint {
  let n: bigint;
  if (typeof raw === 'bigint') {
    n = raw;
  } else {
    const s = raw.trim();
    if (!/^\d+$/.test(s)) {
      throw new Error(`Invalid unsigned integer ${label}: "${raw}"`);
    }
    n = BigInt(s);
  }
  if (n < BigInt(0) || n > MAX_U128) {
    throw new Error(`${label} out of u128 range`);
  }
  return n;
}

/** Exact string-based decimal -> raw integer conversion (zero float loss). */
export function parseToRawAmount(decimalStr: string, precision: number): string {
  assertValidPrecision(precision);
  const s = decimalStr.trim();
  if (!/^\d+(\.\d+)?$/.test(s)) {
    throw new Error(`Invalid decimal amount: "${decimalStr}"`);
  }
  const [whole, frac = ''] = s.split('.');
  if (frac.length > precision) {
    throw new Error(`Too many decimal places (max ${precision}): "${decimalStr}"`);
  }
  const padded = frac.padEnd(precision, '0');
  const val = BigInt(whole + padded);
  if (val > MAX_U128) {
    throw new Error('Amount exceeds u128 maximum');
  }
  return val.toString();
}

/** Exact raw integer -> human decimal string conversion. */
export function formatRawAmount(raw: string | bigint, precision: number): string {
  assertValidPrecision(precision);
  const n = parseU128(raw, 'raw amount');
  if (precision === 0) return n.toString();
  const s = n.toString().padStart(precision + 1, '0');
  const whole = s.slice(0, s.length - precision);
  const frac = s.slice(s.length - precision);
  return `${whole}.${frac}`;
}

export function formatHiveL1Amount(raw: string | bigint, asset: L1Asset): string {
  return `${formatRawAmount(raw, 3)} ${asset}`;
}

/** Anti-griefing L1 HIVE claim-lock fee: max(0.010, ceil(l1Amount * 10 / 10000)). */
export function computeRequiredClaimBurn(l1AmountRaw: string | bigint): string {
  const amt = parseU128(l1AmountRaw, 'l1AmountRaw');
  if (amt === BigInt(0)) {
    throw new Error('l1AmountRaw must be > 0');
  }
  const minBurn = BigInt(HIVEDEX_MIN_CLAIM_BURN_RAW);
  const scaled = (amt * BigInt(HIVEDEX_CLAIM_BURN_BPS) + BigInt(9999)) / BigInt(10000);
  return (scaled > minBurn ? scaled : minBurn).toString();
}

function makeCustomJson(sender: string, payload: Record<string, unknown>): HiveCustomJsonTuple {
  const cleanSender = assertValidHiveAccount(sender);
  return [
    'custom_json',
    {
      id: HIVEDEX_PROTOCOL_ID,
      required_auths: [cleanSender],
      required_posting_auths: [],
      json: JSON.stringify(payload),
    },
  ];
}

/** HiveDEX only acts on native L1 HIVE transfers; HBD transfers with a `hivedex:` memo are ignored. */
function makeHiveTransfer(
  from: string,
  to: string,
  amountRaw: string | bigint,
  memo: string,
): HiveTransferTuple {
  const cleanFrom = assertValidHiveAccount(from);
  const cleanTo = assertValidHiveAccount(to);
  return [
    'transfer',
    {
      from: cleanFrom,
      to: cleanTo,
      amount: formatHiveL1Amount(amountRaw, 'HIVE'),
      memo,
    },
  ];
}

/**
 * Batches the 50.000 HIVE symbol reservation (`hivedex:reserve:<SYMBOL>` -> `@hive-swap.com`)
 * plus `token.create` in one atomic Hive L1 transaction (Active key).
 */
export function buildTokenReserveAndCreate(params: {
  sender: string;
  symbol: string;
  precision: number;
  maxSupplyRaw: string;
  initialSupplyRaw?: string;
  unstakeCooldownBlocks?: number;
  mintable: boolean;
  metadata?: TokenMetadata;
}): HiveOpTuple[] {
  const sender = assertValidHiveAccount(params.sender);
  const symbol = assertValidSymbol(params.symbol);
  assertValidPrecision(params.precision);
  const maxSupply = parseU128(params.maxSupplyRaw, 'maxSupplyRaw');
  if (maxSupply === BigInt(0)) {
    throw new Error('maxSupplyRaw must be > 0');
  }
  const initSup = params.initialSupplyRaw ? parseU128(params.initialSupplyRaw, 'initialSupplyRaw') : BigInt(0);
  if (initSup > maxSupply) {
    throw new Error('initialSupplyRaw cannot exceed maxSupplyRaw');
  }
  if (!params.mintable && initSup === BigInt(0)) {
    throw new Error('Non-mintable token requires initialSupplyRaw > 0');
  }
  const cd = params.unstakeCooldownBlocks ?? 0;
  if (cd !== 0 && (!Number.isInteger(cd) || cd < HIVEDEX_MIN_UNSTAKE_COOLDOWN_BLOCKS || cd > HIVEDEX_MAX_UNSTAKE_COOLDOWN_BLOCKS)) {
    throw new Error(`unstakeCooldownBlocks must be 0 or ${HIVEDEX_MIN_UNSTAKE_COOLDOWN_BLOCKS}..=${HIVEDEX_MAX_UNSTAKE_COOLDOWN_BLOCKS}`);
  }

  const reserveOp = makeHiveTransfer(
    sender,
    HIVEDEX_TOKEN_CREATE_FEE_ACCOUNT,
    HIVEDEX_RESERVE_HIVE_RAW,
    `hivedex:reserve:${symbol}`,
  );
  const payload: Record<string, unknown> = {
    op: 'token.create',
    symbol,
    precision: params.precision,
    max_supply: maxSupply.toString(),
    mintable: params.mintable,
  };
  if (initSup > BigInt(0)) {
    payload.initial_supply = initSup.toString();
  }
  if (cd > 0) {
    payload.unstake_cooldown_blocks = cd;
  }
  if (params.metadata) {
    payload.metadata = {
      name: params.metadata.name,
      icon_url: params.metadata.icon_url,
      website: params.metadata.website,
      description: params.metadata.description,
      metadata_uri: params.metadata.metadata_uri ?? '',
    };
  }
  return [reserveOp, makeCustomJson(sender, payload)];
}

export function buildTokenIssue(params: {
  issuer: string;
  symbol: string;
  to: string;
  amountRaw: string;
  memo?: string;
}): HiveCustomJsonTuple {
  return makeCustomJson(params.issuer, {
    op: 'token.issue',
    symbol: assertValidSymbol(params.symbol),
    to: assertValidHiveAccount(params.to),
    amount: parseU128(params.amountRaw, 'amountRaw').toString(),
    ...(params.memo ? { memo: params.memo } : {}),
  });
}

function encodeBatchRecipients(
  recipients: readonly BatchRecipientInput[],
  disallowAccount?: string,
): [string, string][] {
  if (recipients.length === 0 || recipients.length > HIVEDEX_MAX_BATCH_RECIPIENTS) {
    throw new Error(`recipients must contain 1..=${HIVEDEX_MAX_BATCH_RECIPIENTS} entries`);
  }
  return recipients.map((entry, idx) => {
    const to = assertValidHiveAccount(entry.to);
    if (to === 'null') {
      throw new Error(`recipients[${idx}].to cannot be @null`);
    }
    if (disallowAccount !== undefined && to === disallowAccount) {
      throw new Error(`recipients[${idx}].to cannot be sender`);
    }
    const amt = parseU128(entry.amountRaw, `recipients[${idx}].amountRaw`);
    if (amt === BigInt(0)) {
      throw new Error(`recipients[${idx}].amountRaw must be > 0`);
    }
    return [to, amt.toString()];
  });
}

function assertPayloadFits(op: HiveCustomJsonTuple, memo?: string): HiveCustomJsonTuple {
  const enc = new TextEncoder();
  if (memo !== undefined) {
    const memoBytes = enc.encode(memo).length;
    if (memoBytes > HIVEDEX_MAX_MEMO_BYTES) {
      throw new Error(`memo (${memoBytes} bytes) exceeds ${HIVEDEX_MAX_MEMO_BYTES}-byte limit`);
    }
  }
  const bytes = enc.encode(op[1].json).length;
  if (bytes > HIVEDEX_MAX_PAYLOAD_BYTES) {
    throw new Error(`custom_json payload (${bytes} bytes) exceeds ${HIVEDEX_MAX_PAYLOAD_BYTES}-byte limit`);
  }
  return op;
}

/** Batch-mint tokens to 1..=200 recipients in one atomic Active-key custom_json op. */
export function buildTokenIssueMany(params: {
  issuer: string;
  symbol: string;
  recipients: readonly BatchRecipientInput[];
  memo?: string;
}): HiveCustomJsonTuple {
  const issuer = assertValidHiveAccount(params.issuer);
  const encoded = encodeBatchRecipients(params.recipients);
  return assertPayloadFits(
    makeCustomJson(issuer, {
      op: 'token.issue_many',
      symbol: assertValidSymbol(params.symbol),
      recipients: encoded,
      ...(params.memo ? { memo: params.memo } : {}),
    }),
    params.memo,
  );
}

export function buildTokenRenounceMint(params: {
  issuer: string;
  symbol: string;
}): HiveCustomJsonTuple {
  return makeCustomJson(params.issuer, {
    op: 'token.renounce_mint',
    symbol: assertValidSymbol(params.symbol),
  });
}

export function buildTokenTransferIssuer(params: {
  issuer: string;
  symbol: string;
  newIssuer: string;
}): HiveCustomJsonTuple {
  return makeCustomJson(params.issuer, {
    op: 'token.transfer_issuer',
    symbol: assertValidSymbol(params.symbol),
    new_issuer: assertValidHiveAccount(params.newIssuer),
  });
}

export function buildTokenSetMeta(params: {
  issuer: string;
  symbol: string;
  metadata: TokenMetadata;
}): HiveCustomJsonTuple {
  return makeCustomJson(params.issuer, {
    op: 'token.set_meta',
    symbol: assertValidSymbol(params.symbol),
    metadata: {
      name: params.metadata.name,
      icon_url: params.metadata.icon_url,
      website: params.metadata.website,
      description: params.metadata.description,
      metadata_uri: params.metadata.metadata_uri ?? '',
    },
  });
}

export function buildTokenStake(params: {
  sender: string;
  symbol: string;
  amountRaw: string;
  to?: string;
}): HiveCustomJsonTuple {
  const amt = parseU128(params.amountRaw, 'amountRaw');
  if (amt === BigInt(0)) throw new Error('amountRaw must be > 0');
  return makeCustomJson(params.sender, {
    op: 'token.stake',
    symbol: assertValidSymbol(params.symbol),
    amount: amt.toString(),
    ...(params.to ? { to: assertValidHiveAccount(params.to) } : {}),
  });
}

export function buildTokenUnstake(params: {
  sender: string;
  symbol: string;
  amountRaw: string;
}): HiveCustomJsonTuple {
  const amt = parseU128(params.amountRaw, 'amountRaw');
  if (amt === BigInt(0)) throw new Error('amountRaw must be > 0');
  return makeCustomJson(params.sender, {
    op: 'token.unstake',
    symbol: assertValidSymbol(params.symbol),
    amount: amt.toString(),
  });
}

export function buildTokenCancelUnstake(params: {
  sender: string;
  unstakeId: number;
}): HiveCustomJsonTuple {
  if (!Number.isInteger(params.unstakeId) || params.unstakeId <= 0) {
    throw new Error('unstakeId must be a positive integer');
  }
  return makeCustomJson(params.sender, {
    op: 'token.cancel_unstake',
    unstake_id: params.unstakeId,
  });
}

export function buildTokenDelegate(params: {
  sender: string;
  symbol: string;
  to: string;
  amountRaw: string;
}): HiveCustomJsonTuple {
  const amt = parseU128(params.amountRaw, 'amountRaw');
  if (amt === BigInt(0)) throw new Error('amountRaw must be > 0');
  return makeCustomJson(params.sender, {
    op: 'token.delegate',
    symbol: assertValidSymbol(params.symbol),
    to: assertValidHiveAccount(params.to),
    amount: amt.toString(),
  });
}

export function buildTokenUndelegate(params: {
  sender: string;
  symbol: string;
  from: string;
  amountRaw: string;
}): HiveCustomJsonTuple {
  const amt = parseU128(params.amountRaw, 'amountRaw');
  if (amt === BigInt(0)) throw new Error('amountRaw must be > 0');
  return makeCustomJson(params.sender, {
    op: 'token.undelegate',
    symbol: assertValidSymbol(params.symbol),
    from: assertValidHiveAccount(params.from),
    amount: amt.toString(),
  });
}

export function buildTokenTransfer(params: {
  sender: string;
  symbol: string;
  to: string;
  amountRaw: string;
  memo?: string;
}): HiveCustomJsonTuple {
  return makeCustomJson(params.sender, {
    op: 'token.transfer',
    symbol: assertValidSymbol(params.symbol),
    to: assertValidHiveAccount(params.to),
    amount: parseU128(params.amountRaw, 'amountRaw').toString(),
    ...(params.memo ? { memo: params.memo } : {}),
  });
}

/** Batch-transfer tokens to 1..=200 recipients in one atomic Active-key custom_json op. */
export function buildTokenTransferMany(params: {
  sender: string;
  symbol: string;
  recipients: readonly BatchRecipientInput[];
  memo?: string;
}): HiveCustomJsonTuple {
  const sender = assertValidHiveAccount(params.sender);
  const encoded = encodeBatchRecipients(params.recipients, sender);
  return assertPayloadFits(
    makeCustomJson(sender, {
      op: 'token.transfer_many',
      symbol: assertValidSymbol(params.symbol),
      recipients: encoded,
      ...(params.memo ? { memo: params.memo } : {}),
    }),
    params.memo,
  );
}

export function buildTokenBurn(params: {
  sender: string;
  symbol: string;
  amountRaw: string;
  memo?: string;
}): HiveCustomJsonTuple {
  return makeCustomJson(params.sender, {
    op: 'token.burn',
    symbol: assertValidSymbol(params.symbol),
    amount: parseU128(params.amountRaw, 'amountRaw').toString(),
    ...(params.memo ? { memo: params.memo } : {}),
  });
}

/** Post a Token -> native L1 HIVE sell order (Active key). Amounts are raw integers (HIVE has 3 decimals). */
export function buildOrderCreate(params: {
  seller: string;
  token: string;
  sellAmountRaw: string;
  wantHiveRaw: string;
  minFillHiveRaw?: string;
  expiryBlock: number;
}): HiveCustomJsonTuple {
  const sellAmount = parseU128(params.sellAmountRaw, 'sellAmountRaw');
  if (sellAmount === BigInt(0)) throw new Error('sellAmountRaw must be > 0');
  const minHive = BigInt(HIVEDEX_MIN_ORDER_HIVE_RAW);
  const wantHive = parseU128(params.wantHiveRaw, 'wantHiveRaw');
  if (wantHive < minHive) throw new Error('wantHiveRaw must be at least 0.100 HIVE (100 raw)');
  const minFill = params.minFillHiveRaw ? parseU128(params.minFillHiveRaw, 'minFillHiveRaw') : undefined;
  if (minFill !== undefined && (minFill < minHive || minFill > wantHive)) {
    throw new Error('minFillHiveRaw must be 0.100 HIVE (100 raw)..=wantHiveRaw');
  }
  return makeCustomJson(params.seller, {
    op: 'order.create',
    token: assertValidSymbol(params.token),
    sell_amount: sellAmount.toString(),
    want_hive: wantHive.toString(),
    ...(minFill !== undefined ? { min_fill_hive: minFill.toString() } : {}),
    expiry_block: params.expiryBlock,
  });
}

export function buildOrderCancel(params: {
  seller: string;
  orderId: number;
}): HiveCustomJsonTuple {
  if (!Number.isInteger(params.orderId) || params.orderId <= 0) {
    throw new Error('orderId must be a positive integer');
  }
  return makeCustomJson(params.seller, {
    op: 'order.cancel',
    order_id: params.orderId,
  });
}

/**
 * Step 1 of a zero-custody order fill: send the max(0.010, 0.10% of l1AmountRaw) HIVE claim-lock fee to
 * `@hive-swap-fees` to reserve `l1AmountRaw` of the order for 60 blocks.
 *
 * Optional partner fee: `feeTo` receives `feeBps` (0..=75) on top of the 0.25% base protocol fee, which
 * consensus always credits to `@hive-swap-fees`. `feeTo` and `feeBps` must be given together.
 */
export function buildOrderClaim(params: {
  buyer: string;
  orderId: number;
  l1AmountRaw: string;
  feeTo?: string;
  feeBps?: number;
}): HiveTransferTuple {
  if (!Number.isInteger(params.orderId) || params.orderId <= 0) {
    throw new Error('orderId must be a positive integer');
  }
  const l1Amt = parseU128(params.l1AmountRaw, 'l1AmountRaw');
  if (l1Amt === BigInt(0)) {
    throw new Error('l1AmountRaw must be > 0');
  }
  const burnRaw = computeRequiredClaimBurn(l1Amt);
  const feeTo = params.feeTo ? assertValidHiveAccount(params.feeTo) : undefined;
  if ((feeTo === undefined) !== (params.feeBps === undefined)) {
    throw new Error('feeTo and feeBps must be given together');
  }
  const feeBps = params.feeBps ?? 0;
  if (!Number.isInteger(feeBps) || feeBps < 0 || feeBps > HIVEDEX_MAX_PARTNER_FEE_BPS) {
    throw new Error(`feeBps must be an integer in 0..=${HIVEDEX_MAX_PARTNER_FEE_BPS}`);
  }
  const base = `hivedex:claim:${params.orderId}:${l1Amt.toString()}`;
  const memo = feeTo && feeTo !== HIVEDEX_CLAIM_FEE_ACCOUNT && feeBps > 0 ? `${base}:${feeTo}:${feeBps}` : base;
  return makeHiveTransfer(params.buyer, HIVEDEX_CLAIM_FEE_ACCOUNT, burnRaw, memo);
}

/** Step 2 of a zero-custody order fill: send exactly the claimed L1 HIVE amount directly to the seller. */
export function buildOrderFill(params: {
  buyer: string;
  seller: string;
  claimId: number;
  l1AmountRaw: string;
}): HiveTransferTuple {
  if (!Number.isInteger(params.claimId) || params.claimId <= 0) {
    throw new Error('claimId must be a positive integer');
  }
  return makeHiveTransfer(
    params.buyer,
    params.seller,
    parseU128(params.l1AmountRaw, 'l1AmountRaw'),
    `hivedex:fill:${params.claimId}`,
  );
}
