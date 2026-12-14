import {
  AccountBalances,
  ClaimRecord,
  IndexerNodeInfo,
  L1Asset,
  NodeStatus,
  OrderRecord,
  PoolRecord,
  RewardRecipientInfo,
  SwapQuote,
  TokenRecord,
  VaultSummary,
} from './types.js';

export interface ConsensusCheck {
  agreed: boolean;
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

  private async getJson<T>(path: string): Promise<T> {
    let lastError: unknown;
    const n = this.nodes.length;
    for (let i = 0; i < n; i++) {
      const idx = (this.cursor + i) % n;
      const base = this.nodes[idx];
      try {
        const res = await fetch(`${base}${path}`, {
          headers: { Accept: 'application/json' },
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
    return this.getJson<NodeStatus>('/v1/status');
  }

  async getTokens(): Promise<TokenRecord[]> {
    const res = await this.getJson<{ tokens: TokenRecord[] }>('/v1/tokens');
    return res.tokens;
  }

  async getBalances(account: string): Promise<AccountBalances> {
    return this.getJson<AccountBalances>(`/v1/balances/${encodeURIComponent(account)}`);
  }

  async getPools(): Promise<PoolRecord[]> {
    const res = await this.getJson<{ pools: PoolRecord[] }>('/v1/pools');
    return res.pools;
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
    const res = await this.getJson<{ quote: SwapQuote }>(`/v1/quote?${qs.toString()}`);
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
    return this.getJson<{ orders: OrderRecord[]; active_claims: ClaimRecord[] }>(`/v1/orders${suffix}`);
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
    return this.getJson<RewardRecipientInfo>('/v1/rewards/recipient');
  }

  /** Cross-check `state_root` across all configured RPC nodes at the same synced block. */
  async verifyConsensus(): Promise<ConsensusCheck> {
    const results = await Promise.all(
      this.nodes.map(async (url) => {
        try {
          const res = await fetch(`${url}/v1/status`);
          if (!res.ok) return null;
          const s = (await res.json()) as NodeStatus;
          return { url, synced_block: s.synced_block, state_root: s.state_root };
        } catch {
          return null;
        }
      }),
    );
    const checked = results.filter((x): x is NonNullable<typeof x> => x !== null);
    if (checked.length <= 1) {
      return { agreed: checked.length === 1, checkedNodes: checked };
    }
    // Check agreement among any nodes reporting the exact same block height.
    const byBlock = new Map<number, Set<string>>();
    for (const c of checked) {
      let set = byBlock.get(c.synced_block);
      if (!set) {
        set = new Set();
        byBlock.set(c.synced_block, set);
      }
      set.add(c.state_root);
    }
    for (const [block, roots] of byBlock.entries()) {
      if (roots.size > 1) {
        return {
          agreed: false,
          checkedNodes: checked,
          disagreementReason: `State root divergence at block ${block}`,
        };
      }
    }
    return { agreed: true, checkedNodes: checked };
  }
}
