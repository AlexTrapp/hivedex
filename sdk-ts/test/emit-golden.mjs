import { writeFileSync, mkdirSync } from 'node:fs';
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
} from '../dist/index.js';

const ops = [
  ...buildTokenReserveAndCreate({
    sender: 'alice',
    rewardRecipient: 'witness1',
    symbol: 'pizza',
    precision: 3,
    maxSupplyRaw: '1000000000',
    mintable: true,
    mode: 'standard',
  }),
  ...buildTokenReserveAndCreate({
    sender: 'hivevault',
    rewardRecipient: 'null',
    symbol: 'WHIVE',
    precision: 3,
    maxSupplyRaw: '100000000000',
    mintable: false,
    mode: 'l1_backed',
    backingAsset: 'HIVE',
    vaultAccount: 'hivevault',
    withdrawFeeBps: 10,
  }),
  buildTokenIssue({ issuer: 'alice', symbol: 'PIZZA', to: 'bob', amountRaw: '1000', memo: 'welcome' }),
  buildTokenRenounceMint({ issuer: 'alice', symbol: 'PIZZA' }),
  buildTokenTransfer({ sender: 'alice', symbol: 'PIZZA', to: 'bob', amountRaw: '500' }),
  buildTokenBurn({ sender: 'bob', symbol: 'WHIVE', amountRaw: '1000', memo: 'bob' }),
  buildPoolCreate({ sender: 'alice', tokenA: 'PIZZA', tokenB: 'WHIVE', amountARaw: '100000', amountBRaw: '100000', totalFeeBps: 50 }),
  buildPoolAddLiquidity({ sender: 'alice', poolId: 'PIZZA:WHIVE:50', amountADesiredRaw: '5000', amountBDesiredRaw: '5000', minARaw: '4900', minBRaw: '4900', maxBlock: 95000200 }),
  buildPoolRemoveLiquidity({ sender: 'alice', poolId: 'PIZZA:WHIVE:50', lpSharesRaw: '1000', minARaw: '1', minBRaw: '1', maxBlock: 95000200 }),
  buildPoolSwap({ sender: 'bob', route: ['PIZZA:WHIVE:50'], tokenIn: 'WHIVE', amountInRaw: '10000', minOutRaw: '9000', maxBlock: 95000200, feeTo: 'hive-swap-fees' }),
  buildOrderCreate({ seller: 'alice', token: 'PIZZA', sellAmountRaw: '10000', wantAsset: 'HBD', wantAmountL1Raw: '50000', minFillL1Raw: '1000', expiryBlock: 95000500 }),
  buildOrderCancel({ seller: 'alice', orderId: 1 }),
  buildOrderClaim({ buyer: 'bob', orderId: 1, l1AmountRaw: '25000', burnAsset: 'HBD', feeTo: 'hive-swap-fees' }),
  buildOrderFill({ buyer: 'bob', seller: 'alice', claimId: 1, l1AmountRaw: '25000', asset: 'HBD' }),
  buildVaultPegIn({ sender: 'alice', vaultAccount: 'hivevault', amountL1Raw: '100000', asset: 'HIVE' }),
];

mkdirSync('../crates/protocol/tests', { recursive: true });
writeFileSync('../crates/protocol/tests/ts_golden.json', JSON.stringify(ops, null, 2) + '\n');
console.log(`Wrote ${ops.length} golden TS ops to crates/protocol/tests/ts_golden.json`);
