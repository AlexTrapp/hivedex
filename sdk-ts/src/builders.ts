import {
  FeeTierBps,
  HIVEDEX_PROTOCOL_ID,
  HiveCustomJsonTuple,
  HiveOpTuple,
  HiveTransferTuple,
  L1Asset,
  TokenMetadata,
  TokenMode,
} from './types.js';

/** Exact string-based decimal -> raw integer conversion (zero float loss). */
export function parseToRawAmount(decimalStr: string, precision: number): string {
  const s = decimalStr.trim();
  if (!/^\d+(\.\d+)?$/.test(s)) {
    throw new Error(`Invalid decimal amount: "${decimalStr}"`);
  }
  const [whole, frac = ''] = s.split('.');
  if (frac.length > precision) {
    throw new Error(`Too many decimal places (max ${precision}): "${decimalStr}"`);
  }
  const padded = frac.padEnd(precision, '0');
  return BigInt(whole + padded).toString();
}

/** Exact raw integer -> human decimal string conversion. */
export function formatRawAmount(raw: string | bigint, precision: number): string {
  const n = typeof raw === 'bigint' ? raw : BigInt(raw);
  if (precision === 0) return n.toString();
  const s = n.toString().padStart(precision + 1, '0');
  const whole = s.slice(0, s.length - precision);
  const frac = s.slice(s.length - precision);
  return `${whole}.${frac}`;
}

export function formatHiveL1Amount(raw: string | bigint, asset: L1Asset): string {
  return `${formatRawAmount(raw, 3)} ${asset}`;
}

function makeCustomJson(sender: string, payload: Record<string, unknown>): HiveCustomJsonTuple {
  return [
    'custom_json',
    {
      id: HIVEDEX_PROTOCOL_ID,
      required_auths: [sender],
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
  return [
    'transfer',
    {
      from,
      to,
      amount: formatHiveL1Amount(amountRaw, asset),
      memo,
    },
  ];
}

/** Batches the 50.000 HIVE L1 symbol reservation transfer + `token.create` in one Hive L1 tx. */
export function buildTokenReserveAndCreate(params: {
  sender: string;
  rewardRecipient: string;
  symbol: string;
  precision: number;
  maxSupplyRaw: string;
  mintable: boolean;
  mode: TokenMode;
  backingAsset?: L1Asset;
  vaultAccount?: string;
  withdrawFeeBps?: number;
  metadata?: TokenMetadata;
}): HiveOpTuple[] {
  const symbol = params.symbol.toUpperCase();
  const reserve = makeTransfer(
    params.sender,
    params.rewardRecipient,
    '50000',
    'HIVE',
    `hivedex:reserve:${symbol}`,
  );
  const payload: Record<string, unknown> = {
    op: 'token.create',
    symbol,
    precision: params.mode === 'l1_backed' ? 3 : params.precision,
    max_supply: params.maxSupplyRaw,
    mintable: params.mode === 'l1_backed' ? false : params.mintable,
    mode: params.mode,
  };
  if (params.mode === 'l1_backed') {
    payload.backing_asset = params.backingAsset;
    payload.vault_account = params.vaultAccount;
    payload.withdraw_fee_bps = params.withdrawFeeBps ?? 0;
  }
  if (params.metadata) {
    payload.metadata = params.metadata;
  }
  return [reserve, makeCustomJson(params.sender, payload)];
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
    symbol: params.symbol.toUpperCase(),
    to: params.to,
    amount: params.amountRaw,
    ...(params.memo ? { memo: params.memo } : {}),
  });
}

export function buildTokenRenounceMint(params: {
  issuer: string;
  symbol: string;
}): HiveCustomJsonTuple {
  return makeCustomJson(params.issuer, {
    op: 'token.renounce_mint',
    symbol: params.symbol.toUpperCase(),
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
    symbol: params.symbol.toUpperCase(),
    to: params.to,
    amount: params.amountRaw,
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
    symbol: params.symbol.toUpperCase(),
    amount: params.amountRaw,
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
    token_a: params.tokenA.toUpperCase(),
    token_b: params.tokenB.toUpperCase(),
    amount_a: params.amountARaw,
    amount_b: params.amountBRaw,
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
    pool_id: params.poolId.toUpperCase(),
    amount_a_desired: params.amountADesiredRaw,
    amount_b_desired: params.amountBDesiredRaw,
    min_a: params.minARaw,
    min_b: params.minBRaw,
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
    pool_id: params.poolId.toUpperCase(),
    lp_shares: params.lpSharesRaw,
    min_a: params.minARaw,
    min_b: params.minBRaw,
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
    route: params.route.map((p) => p.toUpperCase()),
    token_in: params.tokenIn.toUpperCase(),
    amount_in: params.amountInRaw,
    min_out: params.minOutRaw,
    max_block: params.maxBlock,
    ...(params.feeTo ? { fee_to: params.feeTo } : {}),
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
    token: params.token.toUpperCase(),
    sell_amount: params.sellAmountRaw,
    want_asset: params.wantAsset,
    want_amount: params.wantAmountL1Raw,
    ...(params.minFillL1Raw ? { min_fill_l1: params.minFillL1Raw } : {}),
    expiry_block: params.expiryBlock,
  });
}

export function buildOrderCancel(params: {
  seller: string;
  orderId: number;
}): HiveCustomJsonTuple {
  return makeCustomJson(params.seller, {
    op: 'order.cancel',
    order_id: params.orderId,
  });
}

/** Step 1 of zero-custody L1 order fill: burn 0.001 HIVE/HBD to @null to reserve the order for 60 blocks. */
export function buildOrderClaim(params: {
  buyer: string;
  orderId: number;
  l1AmountRaw: string;
  burnAsset?: L1Asset;
  feeTo?: string;
}): HiveTransferTuple {
  const memo = params.feeTo
    ? `hivedex:claim:${params.orderId}:${params.l1AmountRaw}:${params.feeTo}`
    : `hivedex:claim:${params.orderId}:${params.l1AmountRaw}`;
  return makeTransfer(params.buyer, 'null', '1', params.burnAsset ?? 'HIVE', memo);
}

/** Step 2 of zero-custody L1 order fill: send exact L1 HIVE/HBD directly to seller. */
export function buildOrderFill(params: {
  buyer: string;
  seller: string;
  claimId: number;
  l1AmountRaw: string;
  asset: L1Asset;
}): HiveTransferTuple {
  return makeTransfer(
    params.buyer,
    params.seller,
    params.l1AmountRaw,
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
  const memo = params.recipient ? `hivedex:peg:${params.recipient}` : 'hivedex:peg';
  return makeTransfer(params.sender, params.vaultAccount, params.amountL1Raw, params.asset, memo);
}
