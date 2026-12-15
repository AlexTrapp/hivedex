export const HIVEDEX_PROTOCOL_ID = 'hivedex';
export const HIVEDEX_RESERVE_HIVE_RAW = '50000'; // 50.000 HIVE total
export const HIVEDEX_RESERVE_BURN_HIVE_RAW = '25000'; // 25.000 HIVE burned to @null
export const HIVEDEX_RESERVE_REWARD_HIVE_RAW = '25000'; // 25.000 HIVE paid to epoch witness indexer
export const HIVEDEX_MIN_CLAIM_BURN_RAW = '10'; // 0.010 HIVE or HBD minimum
export const HIVEDEX_CLAIM_BURN_BPS = 10; // 0.10% of l1_amount
export const HIVEDEX_ALLOWED_FEE_TIERS = [10, 50, 100] as const;
export const HIVEDEX_RESERVED_SYMBOLS = ['HIVE', 'HBD', 'VESTS', 'HP', 'STEEM', 'SBD'] as const;
export const HIVEDEX_MIN_UNSTAKE_COOLDOWN_BLOCKS = 1200; // ~1 hour
export const HIVEDEX_MAX_UNSTAKE_COOLDOWN_BLOCKS = 806400; // ~28 days

export type FeeTierBps = (typeof HIVEDEX_ALLOWED_FEE_TIERS)[number];
export type L1Asset = 'HIVE' | 'HBD';
export type TokenMode = 'standard' | 'l1_backed';

export interface TokenMetadata {
  name: string;
  icon_url: string;
  website: string;
  description: string;
  metadata_uri?: string;
}

export interface TokenRecord {
  symbol: string;
  issuer: string;
  precision: number;
  max_supply: string;
  supply: string;
  mintable: boolean;
  mode: TokenMode;
  unstake_cooldown_blocks?: number;
  created_block: number;
  last_meta_block?: number;
  metadata: TokenMetadata;
}

export interface UnstakeRecord {
  unstake_id: number;
  kind: 'unstake' | 'undelegate';
  account: string;
  symbol: string;
  amount: string;
  created_block: number;
  unlock_block: number;
  status: 'pending' | 'completed' | 'cancelled';
}

export interface StakerSummary {
  account: string;
  staked: string;
  delegated_in: string;
  delegated_out: string;
  effective_stake: string;
  pending_unstake: string;
}

export interface PoolRecord {
  pool_id: string;
  token_a: string;
  token_b: string;
  reserve_a: string;
  reserve_b: string;
  total_lp_shares: string;
  total_fee_bps: FeeTierBps;
  cumulative_vol_a: string;
  cumulative_vol_b: string;
  cumulative_lp_fees_a: string;
  cumulative_lp_fees_b: string;
  created_block: number;
}

export interface QuoteHop {
  pool_id: string;
  token_in: string;
  token_out: string;
  amount_in: string;
  amount_out: string;
  total_fee: string;
  referrer_fee: string;
  lp_fee: string;
  total_fee_bps: number;
}

export interface SwapQuote {
  token_in: string;
  token_out: string;
  amount_in: string;
  amount_out: string;
  referrer_fee: string;
  route: string[];
  hops: QuoteHop[];
}

export interface OrderRecord {
  order_id: number;
  seller: string;
  token: string;
  sell_total: string;
  sell_available: string;
  sell_claimed: string;
  want_asset: L1Asset;
  want_total: string;
  min_fill_l1: string;
  created_block: number;
  expiry_block: number;
  status: 'open' | 'filled' | 'cancelled' | 'expired';
}

export interface ClaimRecord {
  claim_id: number;
  order_id: number;
  buyer: string;
  seller: string;
  token: string;
  token_amount: string;
  want_asset: L1Asset;
  expected_l1_amount: string;
  fee_to: string | null;
  created_block: number;
  expires_block: number;
  status: 'active' | 'filled' | 'expired';
}

export interface VaultRecord {
  symbol: string;
  backing_asset: L1Asset;
  vault_account: string;
  withdraw_fee_bps: number;
  tracked_l1_balance: string;
  pending_withdrawals_total: string;
  pending_withdrawals_count: number;
  fulfilled_count: number;
  total_payout_blocks: number;
}

export interface VaultSummary {
  vault: VaultRecord;
  l2_supply: string;
  solvent: boolean;
  avg_payout_blocks: number | null;
}

export interface IndexerNodeInfo {
  account: string;
  rpc_url: string;
  last_heartbeat_block: number;
  last_state_root: string;
  uptime_7d_epochs: number;
  eligible_for_rewards: boolean;
}

export interface RewardRecipientInfo {
  epoch: number;
  epoch_start_block: number;
  epoch_end_block: number;
  recipient: string;
  prev_recipient: string | null;
  prev_recipient_grace_until: number;
  reserve_fee_hive_raw: string;
  reserve_burn_hive_raw: string;
  reserve_reward_hive_raw: string;
  total_hive_distributed: string;
}

export interface NodeStatus {
  protocol_id: string;
  version: string;
  genesis_block: number;
  synced_block: number;
  chain_lib: number;
  blocks_behind: number;
  state_root: string;
  checkpoint_root: string;
  op_count: number;
  history_days?: number;
  archive_mode?: boolean;
}

export type CandleInterval = '5m' | '15m' | '1h' | '4h' | '1d';

export interface CandleRecord {
  bucket_block: number;
  timestamp: string;
  open: number;
  high: number;
  low: number;
  close: number;
  volume_a: string;
  volume_b: string;
  trades: number;
}

export interface AccountBalances {
  account: string;
  balances: Record<string, string>;
  staked?: Record<string, string>;
  delegated_out?: Record<string, string>;
  delegated_in?: Record<string, string>;
  pending_unstake?: Record<string, string>;
  pending_unstakes?: UnstakeRecord[];
  lp_shares: Record<string, string>;
}

export type HiveCustomJsonTuple = [
  'custom_json',
  {
    id: string;
    required_auths: string[];
    required_posting_auths: string[];
    json: string;
  },
];

export type HiveTransferTuple = [
  'transfer',
  {
    from: string;
    to: string;
    amount: string;
    memo: string;
  },
];

export type HiveOpTuple = HiveCustomJsonTuple | HiveTransferTuple;
