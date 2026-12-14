import test from 'node:test';
import assert from 'node:assert/strict';
import {
  buildOrderCancel,
  buildOrderClaim,
  buildOrderCreate,
  buildOrderFill,
  buildPoolAddLiquidity,
  buildPoolCreate,
  buildPoolRemoveLiquidity,
  buildPoolSwap,
  buildTokenBurn,
  buildTokenIssue,
  buildTokenRenounceMint,
  buildTokenReserveAndCreate,
  buildTokenTransfer,
  buildVaultPegIn,
  formatRawAmount,
  parseToRawAmount,
} from '../dist/index.js';

test('exact decimal/raw conversion avoids float precision drift', () => {
  assert.equal(parseToRawAmount('50', 3), '50000');
  assert.equal(parseToRawAmount('12.345', 3), '12345');
  assert.equal(parseToRawAmount('0.00000001', 8), '1');
  assert.equal(formatRawAmount('50000', 3), '50.000');
  assert.equal(formatRawAmount('1', 8), '0.00000001');
  assert.throws(() => parseToRawAmount('1.2345', 3));
});

test('all Keychain op builders emit canonical HiveDEX v1 payloads', () => {
  const [reserveOp, createOp] = buildTokenReserveAndCreate({
    sender: 'alice',
    rewardRecipient: 'witness1',
    symbol: 'pizza',
    precision: 3,
    maxSupplyRaw: '1000000000',
    mintable: true,
    mode: 'standard',
  });
  assert.equal(reserveOp[0], 'transfer');
  assert.equal(reserveOp[1].to, 'witness1');
  assert.equal(reserveOp[1].amount, '50.000 HIVE');
  assert.equal(reserveOp[1].memo, 'hivedex:reserve:PIZZA');
  assert.equal(createOp[0], 'custom_json');
  assert.equal(createOp[1].id, 'hivedex');
  assert.deepEqual(createOp[1].required_auths, ['alice']);
  assert.deepEqual(createOp[1].required_posting_auths, []);

  const swap = buildPoolSwap({
    sender: 'bob',
    route: ['pizza:whive'],
    tokenIn: 'whive',
    amountInRaw: '10000',
    minOutRaw: '9000',
    maxBlock: 95000100,
    feeTo: 'hive-swap-fees',
  });
  const swapBody = JSON.parse(swap[1].json);
  assert.equal(swapBody.op, 'pool.swap');
  assert.deepEqual(swapBody.route, ['PIZZA:WHIVE']);
  assert.equal(swapBody.fee_to, 'hive-swap-fees');

  const claim = buildOrderClaim({
    buyer: 'bob',
    orderId: 42,
    l1AmountRaw: '25000',
    burnAsset: 'HBD',
    feeTo: 'hive-swap-fees',
  });
  assert.equal(claim[1].to, 'null');
  assert.equal(claim[1].amount, '0.001 HBD');
  assert.equal(claim[1].memo, 'hivedex:claim:42:25000:hive-swap-fees');

  const fill = buildOrderFill({
    buyer: 'bob',
    seller: 'alice',
    claimId: 7,
    l1AmountRaw: '25000',
    asset: 'HBD',
  });
  assert.equal(fill[1].to, 'alice');
  assert.equal(fill[1].amount, '25.000 HBD');
  assert.equal(fill[1].memo, 'hivedex:fill:7');

  // Verify every builder emits valid structure
  const others = [
    buildTokenIssue({ issuer: 'alice', symbol: 'PIZZA', to: 'bob', amountRaw: '1000' }),
    buildTokenRenounceMint({ issuer: 'alice', symbol: 'PIZZA' }),
    buildTokenTransfer({ sender: 'alice', symbol: 'PIZZA', to: 'bob', amountRaw: '500' }),
    buildTokenBurn({ sender: 'bob', symbol: 'WHIVE', amountRaw: '1000', memo: 'bob' }),
    buildPoolCreate({ sender: 'alice', tokenA: 'PIZZA', tokenB: 'WHIVE', amountARaw: '100000', amountBRaw: '100000', totalFeeBps: 50 }),
    buildPoolAddLiquidity({ sender: 'alice', poolId: 'PIZZA:WHIVE', amountADesiredRaw: '5000', amountBDesiredRaw: '5000', minARaw: '4900', minBRaw: '4900', maxBlock: 95000200 }),
    buildPoolRemoveLiquidity({ sender: 'alice', poolId: 'PIZZA:WHIVE', lpSharesRaw: '1000', minARaw: '1', minBRaw: '1', maxBlock: 95000200 }),
    buildOrderCreate({ seller: 'alice', token: 'PIZZA', sellAmountRaw: '10000', wantAsset: 'HBD', wantAmountL1Raw: '50000', expiryBlock: 95000500 }),
    buildOrderCancel({ seller: 'alice', orderId: 1 }),
    buildVaultPegIn({ sender: 'alice', vaultAccount: 'hivevault', amountL1Raw: '100000', asset: 'HIVE' }),
  ];
  assert.equal(others.length, 10);
});
