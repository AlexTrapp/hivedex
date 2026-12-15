import {
  AccountBalances,
  CandleInterval,
  CandleRecord,
  ClaimRecord,
  IndexerNodeInfo,
  L1Asset,
  NodeStatus,
  OrderRecord,
  PoolRecord,
  RewardRecipientInfo,
  StakerSummary,
  SwapQuote,
  TokenRecord,
  VaultSummary,
} from './types.js';

export interface ConsensusCheck {
  agreed: boolean;
  commonBlock?: number;
  checkedNodes: Array<{
    url: string;
    synced_block: number;
    state_root: string;
  }>;
  disagreementReason?: string;
}

export class HiveDexClient {
  private nodes: string[];
  private cursor = 0;

  constructor(nodes: string[]) {
    if (nodes.length === 0) {
      throw new Error('HiveDexClient requires at least one RPC URL');
    }
    this.nodes = nodes.map((u) => u.replace(/\/+$/, ''));
  }

  getNodes(): string[] {
    return [...this.nodes];
  }

  private async getJson<T>(path: string, noStore = false): Promise<T> {
    let lastError: unknown;
    const n = this.nodes.length;
    for (let i = 0; i < n; i++) {
      const idx = (this.cursor + i) % n;
      const base = this.nodes[idx];
      try {
        const res = await fetch(`${base}${path}`, {
          headers: { Accept: 'application/json' },
          ...(noStore ? { cache: 'no-store' as const } : {}),
        });
        const body = (await res.json()) as { ok?: boolean; error?: { code: string; message: string } } & T;
        if (!res.ok || body.ok === false) {
          const msg = body.error ? `${body.error.code}: ${body.error.message}` : `HTTP ${res.status}`;
          if (res.status >= 400 && res.status < 500) {
            throw new Error(msg);
          }
          lastError = new Error(msg);
          continue;
        }
        this.cursor = idx;
        return body;
      } catch (err) {
        if (err instanceof Error && (err.message.startsWith('NO_ROUTE:') || err.message.startsWith('NOT_FOUND:'))) {
          throw err;
        }
        lastError = err;
      }
    }
    throw lastError instanceof Error ? lastError : new Error('All HiveDEX RPC nodes failed');
  }

  async getStatus(): Promise<NodeStatus> {
    return this.getJson<NodeStatus>('/v1/status', true);
  }

  async getStateRootAt(block: number): Promise<{ block: number; state_root: string }> {
    return this.getJson<{ block: number; state_root: string }>(`/v1/state-root/${block}`, true);
  }

  async getTokens(): Promise<TokenRecord[]> {
    const res = await this.getJson<{ tokens: TokenRecord[] }>('/v1/tokens');
    return res.tokens;
  }

  async getStakers(
    symbol: string,
    params?: { limit?: number; offset?: number },
  ): Promise<StakerSummary[]> {
    const qs = new URLSearchParams();
    if (params?.limit) qs.set('limit', String(params.limit));
    if (params?.offset) qs.set('offset', String(params.offset));
    const suffix = qs.toString() ? `?${qs.toString()}` : '';
    const res = await this.getJson<{ stakers: StakerSummary[] }>(
      `/v1/stakers/${encodeURIComponent(symbol.toUpperCase())}${suffix}`,
    );
    return res.stakers;
  }

  async getBalances(account: string): Promise<AccountBalances> {
    return this.getJson<AccountBalances>(`/v1/balances/${encodeURIComponent(account)}`, true);
  }

  async getPools(): Promise<PoolRecord[]> {
    const res = await this.getJson<{ pools: PoolRecord[] }>('/v1/pools');
    return res.pools;
  }

  async getPoolCandles(
    poolId: string,
    interval: CandleInterval = '1h',
    limit = 200,
  ): Promise<CandleRecord[]> {
    const qs = new URLSearchParams({ interval, limit: String(limit) });
    const res = await this.getJson<{ candles: CandleRecord[] }>(
      `/v1/pools/${encodeURIComponent(poolId.toUpperCase())}/candles?${qs.toString()}`,
    );
    return res.candles;
  }

  async getQuote(params: {
    from: string;
    to: string;
    amountRaw: string;
    feeTo?: string;
  }): Promise<SwapQuote> {
    const qs = new URLSearchParams({
      from: params.from.toUpperCase(),
      to: params.to.toUpperCase(),
      amount: params.amountRaw,
    });
    if (params.feeTo) qs.set('fee_to', params.feeTo);
    const res = await this.getJson<{ quote: SwapQuote }>(`/v1/quote?${qs.toString()}`, true);
    return res.quote;
  }

  async getOrders(params?: {
    token?: string;
    asset?: L1Asset;
    status?: 'open' | 'filled' | 'cancelled' | 'expired' | 'all';
  }): Promise<{ orders: OrderRecord[]; active_claims: ClaimRecord[] }> {
    const qs = new URLSearchParams();
    if (params?.token) qs.set('token', params.token.toUpperCase());
    if (params?.asset) qs.set('asset', params.asset);
    if (params?.status) qs.set('status', params.status);
    const suffix = qs.toString() ? `?${qs.toString()}` : '';
    return this.getJson<{ orders: OrderRecord[]; active_claims: ClaimRecord[] }>(`/v1/orders${suffix}`, true);
  }

  async getVaults(): Promise<VaultSummary[]> {
    const res = await this.getJson<{ vaults: VaultSummary[] }>('/v1/vaults');
    return res.vaults;
  }

  async getIndexerNodes(): Promise<IndexerNodeInfo[]> {
    const res = await this.getJson<{ nodes: IndexerNodeInfo[] }>('/v1/nodes');
    return res.nodes;
  }

  async getRewardRecipient(): Promise<RewardRecipientInfo> {
    return this.getJson<RewardRecipientInfo>('/v1/rewards/recipient', true);
  }

  /**
   * Cross-check `state_root` across >= 2 configured RPC nodes at their common height
   * `min(synced_block)` using `/v1/state-root/{block}`.
   */
  async verifyConsensus(): Promise<ConsensusCheck> {
    const results = await Promise.all(
      this.nodes.map(async (url) => {
        try {
          const res = await fetch(`${url}/v1/status`, { cache: 'no-store' });
          if (!res.ok) return null;
          const s = (await res.json()) as NodeStatus;
          if (typeof s.synced_block !== 'number' || typeof s.state_root !== 'string') return null;
          return { url, synced_block: s.synced_block, state_root: s.state_root };
        } catch {
          return null;
        }
      }),
    );
    const checked = results.filter((x): x is NonNullable<typeof x> => x !== null);
    if (checked.length < 2) {
      return {
        agreed: false,
        checkedNodes: checked,
        disagreementReason: 'Quorum requires at least 2 reachable RPC nodes',
      };
    }

    const commonBlock = Math.min(...checked.map((c) => c.synced_block));
    const rootsAtCommon = await Promise.all(
      checked.map(async (c) => {
        if (c.synced_block === commonBlock) return c.state_root;
        try {
          const res = await fetch(`${c.url}/v1/state-root/${commonBlock}`, { cache: 'no-store' });
          if (!res.ok) return null;
          const body = (await res.json()) as { state_root?: string };
          return typeof body.state_root === 'string' ? body.state_root : null;
        } catch {
          return null;
        }
      }),
    );

    const validRoots = rootsAtCommon.filter((r): r is string => r !== null);
    if (validRoots.length < 2) {
      return {
        agreed: false,
        commonBlock,
        checkedNodes: checked,
        disagreementReason: `Unable to fetch common state_root at block ${commonBlock} from >= 2 nodes`,
      };
    }
    const distinct = new Set(validRoots);
    if (distinct.size > 1) {
      return {
        agreed: false,
        commonBlock,
        checkedNodes: checked,
        disagreementReason: `State root divergence at block ${commonBlock}`,
      };
    }
    return { agreed: true, commonBlock, checkedNodes: checked };
  }
}
