import {
  FeeTierBps,
  HIVEDEX_CLAIM_BURN_BPS,
  HIVEDEX_MAX_UNSTAKE_COOLDOWN_BLOCKS,
  HIVEDEX_MIN_CLAIM_BURN_RAW,
  HIVEDEX_MIN_UNSTAKE_COOLDOWN_BLOCKS,
  HIVEDEX_PROTOCOL_ID,
  HIVEDEX_RESERVE_BURN_HIVE_RAW,
  HIVEDEX_RESERVE_REWARD_HIVE_RAW,
  HIVEDEX_RESERVED_SYMBOLS,
  HiveCustomJsonTuple,
  HiveOpTuple,
  HiveTransferTuple,
  L1Asset,
  TokenMetadata,
  TokenMode,
} from './types.js';

const MAX_U128 = BigInt('340282366920938463463374607431768211455');
const SYMBOL_RE = /^[A-Z][A-Z0-9]{1,9}$/;
const POOL_ID_RE = /^[A-Z][A-Z0-9]{1,9}:[A-Z][A-Z0-9]{1,9}:(10|50|100)$/;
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

export function assertValidPoolId(poolId: string): string {
  const pid = poolId.trim().toUpperCase();
  if (!POOL_ID_RE.test(pid)) {
    throw new Error(`Invalid HiveDEX pool ID (expected AAA:BBB:50): "${poolId}"`);
  }
  return pid;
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

/** Anti-griefing L1 claim burn: max(0.010, ceil(l1Amount * 10 / 10000)). */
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

function makeTransfer(
  from: string,
  to: string,
  amountRaw: string | bigint,
  asset: L1Asset,
  memo: string,
): HiveTransferTuple {
  const cleanFrom = assertValidHiveAccount(from);
  const cleanTo = assertValidHiveAccount(to);
  return [
    'transfer',
    {
      from: cleanFrom,
      to: cleanTo,
      amount: formatHiveL1Amount(amountRaw, asset),
      memo,
    },
  ];
}

/**
 * Batches the 50.000 HIVE split reservation (25 HIVE burn to @null + 25 HIVE reward to epoch indexer)
 * plus `token.create` in a single atomic Hive L1 transaction.
 */
export function buildTokenReserveAndCreate(params: {
  sender: string;
  rewardRecipient: string;
  symbol: string;
  precision: number;
  maxSupplyRaw: string;
  initialSupplyRaw?: string;
  unstakeCooldownBlocks?: number;
  mintable: boolean;
  mode: TokenMode;
  backingAsset?: L1Asset;
  vaultAccount?: string;
  withdrawFeeBps?: number;
  metadata?: TokenMetadata;
}): HiveOpTuple[] {
  const sender = assertValidHiveAccount(params.sender);
  const rewardRecipient = assertValidHiveAccount(params.rewardRecipient);
  const symbol = assertValidSymbol(params.symbol);
  const precision = params.mode === 'l1_backed' ? 3 : params.precision;
  assertValidPrecision(precision);
  const maxSupply = parseU128(params.maxSupplyRaw, 'maxSupplyRaw');
  if (maxSupply === BigInt(0)) {
    throw new Error('maxSupplyRaw must be > 0');
  }

  const reserveBurn = makeTransfer(
    sender,
    'null',
    HIVEDEX_RESERVE_BURN_HIVE_RAW,
    'HIVE',
    `hivedex:reserve-burn:${symbol}`,
  );
  const reserveReward = makeTransfer(
    sender,
    rewardRecipient,
    HIVEDEX_RESERVE_REWARD_HIVE_RAW,
    'HIVE',
    `hivedex:reserve:${symbol}`,
  );
  const payload: Record<string, unknown> = {
    op: 'token.create',
    symbol,
    precision,
    max_supply: maxSupply.toString(),
    mintable: params.mode === 'l1_backed' ? false : params.mintable,
    mode: params.mode,
  };
  if (params.mode === 'standard') {
    const initSup = params.initialSupplyRaw ? parseU128(params.initialSupplyRaw, 'initialSupplyRaw') : BigInt(0);
    if (initSup > maxSupply) {
      throw new Error('initialSupplyRaw cannot exceed maxSupplyRaw');
    }
    if (!params.mintable && initSup === BigInt(0)) {
      throw new Error('Non-mintable standard token requires initialSupplyRaw > 0');
    }
    if (initSup > BigInt(0)) {
      payload.initial_supply = initSup.toString();
    }
    const cd = params.unstakeCooldownBlocks ?? 0;
    if (cd !== 0 && (!Number.isInteger(cd) || cd < HIVEDEX_MIN_UNSTAKE_COOLDOWN_BLOCKS || cd > HIVEDEX_MAX_UNSTAKE_COOLDOWN_BLOCKS)) {
      throw new Error(`unstakeCooldownBlocks must be 0 or ${HIVEDEX_MIN_UNSTAKE_COOLDOWN_BLOCKS}..=${HIVEDEX_MAX_UNSTAKE_COOLDOWN_BLOCKS}`);
    }
    if (cd > 0) {
      payload.unstake_cooldown_blocks = cd;
    }
  } else {
    if (!params.backingAsset) {
      throw new Error('l1_backed token requires backingAsset');
    }
    const vaultAccount = assertValidHiveAccount(params.vaultAccount ?? '');
    if (vaultAccount === 'null' || vaultAccount !== sender) {
      throw new Error('l1_backed vaultAccount must equal sender and cannot be null');
    }
    payload.backing_asset = params.backingAsset;
    payload.vault_account = vaultAccount;
    payload.withdraw_fee_bps = params.withdrawFeeBps ?? 0;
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
  return [reserveBurn, reserveReward, makeCustomJson(sender, payload)];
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

export function buildPoolCreate(params: {
  sender: string;
  tokenA: string;
  tokenB: string;
  amountARaw: string;
  amountBRaw: string;
  totalFeeBps: FeeTierBps;
}): HiveCustomJsonTuple {
  return makeCustomJson(params.sender, {
    op: 'pool.create',
    token_a: assertValidSymbol(params.tokenA),
    token_b: assertValidSymbol(params.tokenB),
    amount_a: parseU128(params.amountARaw, 'amountARaw').toString(),
    amount_b: parseU128(params.amountBRaw, 'amountBRaw').toString(),
    total_fee_bps: params.totalFeeBps,
  });
}

export function buildPoolAddLiquidity(params: {
  sender: string;
  poolId: string;
  amountADesiredRaw: string;
  amountBDesiredRaw: string;
  minARaw: string;
  minBRaw: string;
  maxBlock: number;
}): HiveCustomJsonTuple {
  return makeCustomJson(params.sender, {
    op: 'pool.add_liquidity',
    pool_id: assertValidPoolId(params.poolId),
    amount_a_desired: parseU128(params.amountADesiredRaw, 'amountADesiredRaw').toString(),
    amount_b_desired: parseU128(params.amountBDesiredRaw, 'amountBDesiredRaw').toString(),
    min_a: parseU128(params.minARaw, 'minARaw').toString(),
    min_b: parseU128(params.minBRaw, 'minBRaw').toString(),
    max_block: params.maxBlock,
  });
}

export function buildPoolRemoveLiquidity(params: {
  sender: string;
  poolId: string;
  lpSharesRaw: string;
  minARaw: string;
  minBRaw: string;
  maxBlock: number;
}): HiveCustomJsonTuple {
  return makeCustomJson(params.sender, {
    op: 'pool.remove_liquidity',
    pool_id: assertValidPoolId(params.poolId),
    lp_shares: parseU128(params.lpSharesRaw, 'lpSharesRaw').toString(),
    min_a: parseU128(params.minARaw, 'minARaw').toString(),
    min_b: parseU128(params.minBRaw, 'minBRaw').toString(),
    max_block: params.maxBlock,
  });
}

export function buildPoolSwap(params: {
  sender: string;
  route: string[];
  tokenIn: string;
  amountInRaw: string;
  minOutRaw: string;
  maxBlock: number;
  feeTo?: string;
}): HiveCustomJsonTuple {
  return makeCustomJson(params.sender, {
    op: 'pool.swap',
    route: params.route.map((p) => assertValidPoolId(p)),
    token_in: assertValidSymbol(params.tokenIn),
    amount_in: parseU128(params.amountInRaw, 'amountInRaw').toString(),
    min_out: parseU128(params.minOutRaw, 'minOutRaw').toString(),
    max_block: params.maxBlock,
    ...(params.feeTo ? { fee_to: assertValidHiveAccount(params.feeTo) } : {}),
  });
}

export function buildOrderCreate(params: {
  seller: string;
  token: string;
  sellAmountRaw: string;
  wantAsset: L1Asset;
  wantAmountL1Raw: string;
  minFillL1Raw?: string;
  expiryBlock: number;
}): HiveCustomJsonTuple {
  return makeCustomJson(params.seller, {
    op: 'order.create',
    token: assertValidSymbol(params.token),
    sell_amount: parseU128(params.sellAmountRaw, 'sellAmountRaw').toString(),
    want_asset: params.wantAsset,
    want_amount: parseU128(params.wantAmountL1Raw, 'wantAmountL1Raw').toString(),
    ...(params.minFillL1Raw
      ? { min_fill_l1: parseU128(params.minFillL1Raw, 'minFillL1Raw').toString() }
      : {}),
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
 * Step 1 of zero-custody L1 order fill: burn max(0.010, 0.10% of l1Amount) HIVE/HBD to @null
 * to reserve the order for up to 60 blocks (clamped to order.expiry_block).
 */
export function buildOrderClaim(params: {
  buyer: string;
  orderId: number;
  l1AmountRaw: string;
  burnAsset?: L1Asset;
  feeTo?: string;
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
  const memo = feeTo
    ? `hivedex:claim:${params.orderId}:${l1Amt.toString()}:${feeTo}`
    : `hivedex:claim:${params.orderId}:${l1Amt.toString()}`;
  return makeTransfer(params.buyer, 'null', burnRaw, params.burnAsset ?? 'HIVE', memo);
}

/** Step 2 of zero-custody L1 order fill: send exact L1 HIVE/HBD directly to seller. */
export function buildOrderFill(params: {
  buyer: string;
  seller: string;
  claimId: number;
  l1AmountRaw: string;
  asset: L1Asset;
}): HiveTransferTuple {
  if (!Number.isInteger(params.claimId) || params.claimId <= 0) {
    throw new Error('claimId must be a positive integer');
  }
  return makeTransfer(
    params.buyer,
    params.seller,
    parseU128(params.l1AmountRaw, 'l1AmountRaw'),
    params.asset,
    `hivedex:fill:${params.claimId}`,
  );
}

/** Auto-mint peg-in to any `l1_backed` vault account (zero bot needed). */
export function buildVaultPegIn(params: {
  sender: string;
  vaultAccount: string;
  amountL1Raw: string;
  asset: L1Asset;
  recipient?: string;
}): HiveTransferTuple {
  const recipient = params.recipient ? assertValidHiveAccount(params.recipient) : undefined;
  const memo = recipient ? `hivedex:peg:${recipient}` : 'hivedex:peg';
  return makeTransfer(
    params.sender,
    params.vaultAccount,
    parseU128(params.amountL1Raw, 'amountL1Raw'),
    params.asset,
    memo,
  );
}
