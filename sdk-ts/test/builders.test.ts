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
  buildTokenCancelUnstake,
  buildTokenDelegate,
  buildTokenIssue,
  buildTokenRenounceMint,
  buildTokenReserveAndCreate,
  buildTokenSetMeta,
  buildTokenStake,
  buildTokenTransfer,
  buildTokenTransferIssuer,
  buildTokenUndelegate,
  buildTokenUnstake,
  buildVaultPegIn,
  computeRequiredClaimBurn,
  formatRawAmount,
  parseToRawAmount,
} from '../dist/index.js';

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

test('all Keychain op builders emit canonical hardened HiveDEX v1 payloads', () => {
  const [burnOp, rewardOp, createOp] = buildTokenReserveAndCreate({
    sender: 'alice',
    rewardRecipient: 'witness1',
    symbol: 'pizza',
    precision: 3,
    maxSupplyRaw: '1000000000',
    mintable: true,
    mode: 'standard',
  });
  assert.equal(burnOp[0], 'transfer');
  assert.equal(burnOp[1].to, 'null');
  assert.equal(burnOp[1].amount, '25.000 HIVE');
  assert.equal(burnOp[1].memo, 'hivedex:reserve-burn:PIZZA');
  assert.equal(rewardOp[0], 'transfer');
  assert.equal(rewardOp[1].to, 'witness1');
  assert.equal(rewardOp[1].amount, '25.000 HIVE');
  assert.equal(rewardOp[1].memo, 'hivedex:reserve:PIZZA');
  assert.equal(createOp[0], 'custom_json');
  assert.equal(createOp[1].id, 'hivedex');
  assert.deepEqual(createOp[1].required_auths, ['alice']);
  assert.deepEqual(createOp[1].required_posting_auths, []);

  // Rejects reserved native Hive symbols and bricked non-mintable 0-initial-supply tokens
  assert.throws(() =>
    buildTokenReserveAndCreate({
      sender: 'alice',
      rewardRecipient: 'null',
      symbol: 'HIVE',
      precision: 3,
      maxSupplyRaw: '1000000',
      mintable: true,
      mode: 'standard',
    }),
  );
  assert.throws(() =>
    buildTokenReserveAndCreate({
      sender: 'alice',
      rewardRecipient: 'null',
      symbol: 'BRICK',
      precision: 3,
      maxSupplyRaw: '1000000',
      mintable: false,
      mode: 'standard',
    }),
  );

  // Rejects l1_backed hijack where vaultAccount != sender or vaultAccount == null
  assert.throws(() =>
    buildTokenReserveAndCreate({
      sender: 'attacker',
      rewardRecipient: 'null',
      symbol: 'EVIL',
      precision: 3,
      maxSupplyRaw: '1000000',
      mintable: false,
      mode: 'l1_backed',
      backingAsset: 'HIVE',
      vaultAccount: 'binance',
    }),
  );

  const swap = buildPoolSwap({
    sender: 'bob',
    route: ['pizza:whive:50'],
    tokenIn: 'whive',
    amountInRaw: '10000',
    minOutRaw: '9000',
    maxBlock: 95000100,
    feeTo: 'hive-swap-fees',
  });
  const swapBody = JSON.parse(swap[1].json);
  assert.equal(swapBody.op, 'pool.swap');
  assert.deepEqual(swapBody.route, ['PIZZA:WHIVE:50']);
  assert.equal(swapBody.fee_to, 'hive-swap-fees');

  // Rejects old 2-part PoolId without fee tier
  assert.throws(() =>
    buildPoolSwap({
      sender: 'bob',
      route: ['PIZZA:WHIVE'],
      tokenIn: 'WHIVE',
      amountInRaw: '10000',
      minOutRaw: '9000',
      maxBlock: 95000100,
    }),
  );

  // Scaled claim burn: 25.000 HBD -> 0.025 HBD (25 raw); small 1.000 HIVE -> min 0.010 HIVE (10 raw)
  assert.equal(computeRequiredClaimBurn('1000'), '10');
  assert.equal(computeRequiredClaimBurn('25000'), '25');
  const claim = buildOrderClaim({
    buyer: 'bob',
    orderId: 42,
    l1AmountRaw: '25000',
    burnAsset: 'HBD',
    feeTo: 'hive-swap-fees',
  });
  assert.equal(claim[1].to, 'null');
  assert.equal(claim[1].amount, '0.025 HBD');
  assert.equal(claim[1].memo, 'hivedex:claim:42:25000:hive-swap-fees');

  // Memo injection blocked by account validation
  assert.throws(() =>
    buildOrderClaim({
      buyer: 'bob',
      orderId: 42,
      l1AmountRaw: '25000',
      feeTo: 'bad:colon',
    }),
  );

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

  const others = [
    buildTokenIssue({ issuer: 'alice', symbol: 'PIZZA', to: 'bob', amountRaw: '1000' }),
    buildTokenRenounceMint({ issuer: 'alice', symbol: 'PIZZA' }),
    buildTokenTransferIssuer({ issuer: 'alice', symbol: 'PIZZA', newIssuer: 'bob' }),
    buildTokenSetMeta({
      issuer: 'alice',
      symbol: 'PIZZA',
      metadata: { name: 'Pizza', icon_url: 'ipfs://QmTest', website: 'https://hive.pizza', description: 'Yum', metadata_uri: '' },
    }),
    buildTokenStake({ sender: 'alice', symbol: 'PIZZA', amountRaw: '1000' }),
    buildTokenUnstake({ sender: 'alice', symbol: 'PIZZA', amountRaw: '500' }),
    buildTokenCancelUnstake({ sender: 'alice', unstakeId: 1 }),
    buildTokenDelegate({ sender: 'alice', symbol: 'PIZZA', to: 'bob', amountRaw: '250' }),
    buildTokenUndelegate({ sender: 'alice', symbol: 'PIZZA', from: 'bob', amountRaw: '250' }),
    buildTokenTransfer({ sender: 'alice', symbol: 'PIZZA', to: 'bob', amountRaw: '500' }),
    buildTokenBurn({ sender: 'bob', symbol: 'WHIVE', amountRaw: '1000', memo: 'bob' }),
    buildPoolCreate({ sender: 'alice', tokenA: 'PIZZA', tokenB: 'WHIVE', amountARaw: '100000', amountBRaw: '100000', totalFeeBps: 50 }),
    buildPoolAddLiquidity({ sender: 'alice', poolId: 'PIZZA:WHIVE:50', amountADesiredRaw: '5000', amountBDesiredRaw: '5000', minARaw: '4900', minBRaw: '4900', maxBlock: 95000200 }),
    buildPoolRemoveLiquidity({ sender: 'alice', poolId: 'PIZZA:WHIVE:50', lpSharesRaw: '1000', minARaw: '1', minBRaw: '1', maxBlock: 95000200 }),
    buildOrderCreate({ seller: 'alice', token: 'PIZZA', sellAmountRaw: '10000', wantAsset: 'HBD', wantAmountL1Raw: '50000', expiryBlock: 95000500 }),
    buildOrderCancel({ seller: 'alice', orderId: 1 }),
    buildVaultPegIn({ sender: 'alice', vaultAccount: 'hivevault', amountL1Raw: '100000', asset: 'HIVE' }),
  ];
  assert.equal(others.length, 17);
});
