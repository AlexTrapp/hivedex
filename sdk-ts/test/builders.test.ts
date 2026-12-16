import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import * as sdk from '../dist/index.js';
import {
  buildOrderClaim,
  buildOrderCreate,
  buildTokenIssueMany,
  buildTokenReserveAndCreate,
  buildTokenTransferMany,
  computeRequiredClaimBurn,
  formatRawAmount,
  parseToRawAmount,
} from '../dist/index.js';
import { GOLDEN_PATH, goldenOps } from './golden-ops.mjs';

type Op = [string, Record<string, unknown>];

function activeJson(op: Op, sender: string): Record<string, unknown> {
  assert.equal(op[0], 'custom_json');
  assert.equal(op[1].id, 'hivedex');
  assert.deepEqual(op[1].required_auths, [sender]);
  assert.deepEqual(op[1].required_posting_auths, []);
  return JSON.parse(op[1].json as string);
}

test('exact decimal/raw conversion avoids float precision drift and validates bounds', () => {
  assert.equal(parseToRawAmount('50', 3), '50000');
  assert.equal(parseToRawAmount('12.345', 3), '12345');
  assert.equal(parseToRawAmount('0.00000001', 8), '1');
  assert.equal(formatRawAmount('50000', 3), '50.000');
  assert.equal(formatRawAmount('1', 8), '0.00000001');
  assert.throws(() => parseToRawAmount('1.2345', 3));
  assert.throws(() => parseToRawAmount('1', 9));
  assert.throws(() => formatRawAmount('-10', 3));
});

test('protocol constants match crates/protocol/src/constants.rs', () => {
  assert.equal(sdk.HIVEDEX_PROTOCOL_ID, 'hivedex');
  assert.equal(sdk.HIVEDEX_TOKEN_CREATE_FEE_ACCOUNT, 'hive-swap.com');
  assert.equal(sdk.HIVEDEX_CLAIM_FEE_ACCOUNT, 'hive-swap-fees');
  assert.equal(sdk.HIVEDEX_RESERVE_HIVE_RAW, '50000');
  assert.equal(sdk.HIVEDEX_MIN_CLAIM_BURN_RAW, '1');
  assert.equal(sdk.HIVEDEX_CLAIM_BURN_BPS, 10);
  assert.equal(sdk.HIVEDEX_MIN_ORDER_HIVE_RAW, '100');
  assert.equal(sdk.HIVEDEX_PROTOCOL_TRADE_FEE_BPS, 25);
  assert.equal(sdk.HIVEDEX_MAX_PARTNER_FEE_BPS, 75);
  assert.equal(sdk.HIVEDEX_MAX_PAYLOAD_BYTES, 8192);
  assert.equal(sdk.HIVEDEX_MAX_BATCH_RECIPIENTS, 200);
});

test('builders for features the protocol does not have are gone', () => {
  for (const name of [
    'buildVaultPegIn',
    'buildPoolCreate',
    'buildPoolAddLiquidity',
    'buildPoolRemoveLiquidity',
    'buildPoolSwap',
    'assertValidPoolId',
    'HIVEDEX_ALLOWED_FEE_TIERS',
  ]) {
    assert.equal(name in sdk, false, `${name} should not be exported`);
  }
});

test('every builder emits the exact shape the Rust parser expects', () => {
  const g = goldenOps() as Record<string, Op>;

  // Token creation: 50.000 HIVE to @hive-swap.com, then token.create from the same account.
  assert.deepEqual(g.token_reserve, [
    'transfer',
    { from: 'alice', to: 'hive-swap.com', amount: '50.000 HIVE', memo: 'hivedex:reserve:PIZZA' },
  ]);
  assert.deepEqual(activeJson(g.token_create, 'alice'), {
    op: 'token.create',
    symbol: 'PIZZA',
    precision: 3,
    max_supply: '1000000000',
    mintable: true,
    initial_supply: '100000',
    unstake_cooldown_blocks: 28800,
    metadata: {
      name: 'Hive Pizza',
      icon_url: 'ipfs://QmPizzaIconHash',
      website: 'https://hive.pizza',
      description: 'Community gaming token',
      metadata_uri: 'ipfs://QmPizzaMetaJson',
    },
  });

  assert.deepEqual(activeJson(g.token_issue, 'alice'), {
    op: 'token.issue', symbol: 'PIZZA', to: 'bob', amount: '1000', memo: 'welcome',
  });
  assert.deepEqual(activeJson(g.token_issue_many, 'alice'), {
    op: 'token.issue_many',
    symbol: 'PIZZA',
    recipients: [['bob', '1000'], ['carol', '2500']],
    memo: 'airdrop',
  });
  assert.deepEqual(activeJson(g.token_renounce_mint, 'alice'), { op: 'token.renounce_mint', symbol: 'PIZZA' });
  assert.deepEqual(activeJson(g.token_transfer_issuer, 'alice'), {
    op: 'token.transfer_issuer', symbol: 'PIZZA', new_issuer: 'bob',
  });
  assert.deepEqual(activeJson(g.token_set_meta, 'bob'), {
    op: 'token.set_meta',
    symbol: 'PIZZA',
    metadata: {
      name: 'Hive Pizza v2',
      icon_url: 'https://hive.pizza/icon.png',
      website: 'https://hive.pizza',
      description: 'Updated description',
      metadata_uri: 'ipfs://QmUpdatedMeta',
    },
  });
  assert.deepEqual(activeJson(g.token_stake, 'alice'), { op: 'token.stake', symbol: 'PIZZA', amount: '5000', to: 'bob' });
  assert.deepEqual(activeJson(g.token_unstake, 'bob'), { op: 'token.unstake', symbol: 'PIZZA', amount: '2000' });
  assert.deepEqual(activeJson(g.token_cancel_unstake, 'bob'), { op: 'token.cancel_unstake', unstake_id: 1 });
  assert.deepEqual(activeJson(g.token_delegate, 'bob'), {
    op: 'token.delegate', symbol: 'PIZZA', to: 'alice', amount: '1000',
  });
  assert.deepEqual(activeJson(g.token_undelegate, 'bob'), {
    op: 'token.undelegate', symbol: 'PIZZA', from: 'alice', amount: '1000',
  });
  assert.deepEqual(activeJson(g.token_transfer, 'alice'), {
    op: 'token.transfer', symbol: 'PIZZA', to: 'bob', amount: '500', memo: 'gift',
  });
  assert.deepEqual(activeJson(g.token_transfer_many, 'alice'), {
    op: 'token.transfer_many',
    symbol: 'PIZZA',
    recipients: [['bob', '500'], ['carol', '750']],
    memo: 'rewards',
  });
  assert.deepEqual(activeJson(g.token_burn, 'bob'), { op: 'token.burn', symbol: 'PIZZA', amount: '1000' });

  assert.deepEqual(activeJson(g.order_create, 'alice'), {
    op: 'order.create',
    token: 'PIZZA',
    sell_amount: '10000',
    want_hive: '50000',
    min_fill_hive: '1000',
    expiry_block: 95000500,
  });
  assert.deepEqual(activeJson(g.order_cancel, 'alice'), { op: 'order.cancel', order_id: 1 });

  // Claim: max(0.010, 0.10% of 25.000) = 0.025 HIVE lock fee to @hive-swap-fees.
  assert.deepEqual(g.order_claim, [
    'transfer',
    { from: 'bob', to: 'hive-swap-fees', amount: '0.025 HIVE', memo: 'hivedex:claim:1:25000' },
  ]);
  assert.deepEqual(g.order_claim_partner, [
    'transfer',
    { from: 'bob', to: 'hive-swap-fees', amount: '0.025 HIVE', memo: 'hivedex:claim:1:25000:peakd:50' },
  ]);
  // Fill: exact claimed HIVE straight to the seller.
  assert.deepEqual(g.order_fill, [
    'transfer',
    { from: 'bob', to: 'alice', amount: '25.000 HIVE', memo: 'hivedex:fill:7' },
  ]);
});

test('golden file consumed by the Rust parser test is up to date', () => {
  const committed = JSON.parse(readFileSync(GOLDEN_PATH, 'utf8'));
  assert.deepEqual(committed, JSON.parse(JSON.stringify(goldenOps())), 'run `node test/emit-golden.mjs` after `npm run build`');
});

test('builders reject inputs the protocol would reject or ignore', () => {
  const create = { sender: 'alice', symbol: 'PIZZA', precision: 3, maxSupplyRaw: '1000000', mintable: true };
  assert.throws(() => buildTokenReserveAndCreate({ ...create, symbol: 'HIVE' }));
  assert.throws(() => buildTokenReserveAndCreate({ ...create, mintable: false }));
  assert.throws(() => buildTokenReserveAndCreate({ ...create, unstakeCooldownBlocks: 100 }));

  const order = { seller: 'alice', token: 'PIZZA', sellAmountRaw: '1', wantHiveRaw: '100', expiryBlock: 1 };
  assert.throws(() => buildOrderCreate({ ...order, wantHiveRaw: '99' }));
  assert.throws(() => buildOrderCreate({ ...order, minFillHiveRaw: '99' }));
  assert.throws(() => buildOrderCreate({ ...order, minFillHiveRaw: '101' }));
  assert.throws(() => buildOrderCreate({ ...order, sellAmountRaw: '0' }));

  assert.equal(computeRequiredClaimBurn('100'), '1');
  assert.equal(computeRequiredClaimBurn('1000'), '1');
  assert.equal(computeRequiredClaimBurn('25000'), '25');
  assert.equal(computeRequiredClaimBurn('25001'), '26');
  const claim = { buyer: 'bob', orderId: 42, l1AmountRaw: '25000' };
  assert.throws(() => buildOrderClaim({ ...claim, feeTo: 'bad:colon', feeBps: 10 }));
  assert.throws(() => buildOrderClaim({ ...claim, feeTo: 'peakd', feeBps: 76 }));
  assert.throws(() => buildOrderClaim({ ...claim, feeTo: 'peakd' }));
  assert.throws(() => buildOrderClaim({ ...claim, feeBps: 10 }));
  // A 0 bps partner fee or the protocol fee account adds nothing, so the memo stays 3-part.
  assert.equal(buildOrderClaim({ ...claim, feeTo: 'peakd', feeBps: 0 })[1].memo, 'hivedex:claim:42:25000');
  assert.equal(buildOrderClaim({ ...claim, feeTo: 'hive-swap-fees', feeBps: 25 })[1].memo, 'hivedex:claim:42:25000');

  // Batch token op bounds
  assert.throws(() => buildTokenTransferMany({ sender: 'alice', symbol: 'PIZZA', recipients: [] }));
  assert.throws(() => buildTokenIssueMany({ issuer: 'alice', symbol: 'PIZZA', recipients: [] }));
  assert.throws(() => buildTokenTransferMany({ sender: 'alice', symbol: 'PIZZA', recipients: [{ to: 'alice', amountRaw: '10' }] }));
  assert.throws(() => buildTokenTransferMany({ sender: 'alice', symbol: 'PIZZA', recipients: [{ to: 'null', amountRaw: '10' }] }));
  assert.throws(() => buildTokenIssueMany({ issuer: 'alice', symbol: 'PIZZA', recipients: [{ to: 'null', amountRaw: '10' }] }));
  assert.throws(() => buildTokenTransferMany({ sender: 'alice', symbol: 'PIZZA', recipients: [{ to: 'bob', amountRaw: '0' }] }));
  const tooMany = Array.from({ length: 201 }, (_, i) => ({ to: `user${String(i).padStart(3, '0')}`, amountRaw: '10' }));
  assert.throws(() => buildTokenTransferMany({ sender: 'alice', symbol: 'PIZZA', recipients: tooMany }));
  const maxBatch = Array.from({ length: 200 }, (_, i) => ({ to: `user${String(i).padStart(3, '0')}`, amountRaw: '1000' }));
  assert.doesNotThrow(() => buildTokenTransferMany({ sender: 'alice', symbol: 'PIZZA', recipients: maxBatch }));
  const oversized = Array.from({ length: 200 }, (_, i) => ({
    to: `longaccount${String(i).padStart(5, '0')}`,
    amountRaw: '100000000000000000000000000',
  }));
  assert.throws(() => buildTokenTransferMany({ sender: 'alice', symbol: 'PIZZA', recipients: oversized }));
  assert.throws(() =>
    buildTokenTransferMany({
      sender: 'alice',
      symbol: 'PIZZA',
      recipients: [{ to: 'bob', amountRaw: '10' }],
      memo: 'x'.repeat(257),
    }),
  );
  assert.throws(() =>
    buildTokenIssueMany({
      issuer: 'alice',
      symbol: 'PIZZA',
      recipients: [{ to: 'bob', amountRaw: '10' }],
      memo: 'x'.repeat(257),
    }),
  );
});
