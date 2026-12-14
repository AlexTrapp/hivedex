//! Deterministic 1..=3 hop AMM quote router sharing `hivedex_protocol::compute_swap_hop` verbatim.

use hivedex_protocol::{compute_swap_hop, u128_str, MAX_SWAP_HOPS};
use serde::{Deserialize, Serialize};

use crate::state::PoolRecord;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuoteHop {
    pub pool_id: String,
    pub token_in: String,
    pub token_out: String,
    #[serde(with = "u128_str")]
    pub amount_in: u128,
    #[serde(with = "u128_str")]
    pub amount_out: u128,
    #[serde(with = "u128_str")]
    pub total_fee: u128,
    #[serde(with = "u128_str")]
    pub referrer_fee: u128,
    #[serde(with = "u128_str")]
    pub lp_fee: u128,
    pub total_fee_bps: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwapQuote {
    pub token_in: String,
    pub token_out: String,
    #[serde(with = "u128_str")]
    pub amount_in: u128,
    #[serde(with = "u128_str")]
    pub amount_out: u128,
    #[serde(with = "u128_str")]
    pub referrer_fee: u128,
    pub route: Vec<String>,
    pub hops: Vec<QuoteHop>,
}

/// Find the highest-output 1..=3 hop route from `token_in` to `token_out`.
pub fn quote_best_route(
    pools: &[PoolRecord],
    token_in: &str,
    token_out: &str,
    amount_in: u128,
    has_referrer: bool,
) -> Option<SwapQuote> {
    if token_in == token_out || amount_in == 0 || pools.is_empty() {
        return None;
    }

    let mut best: Option<SwapQuote> = None;
    let mut visited_pools = vec![false; pools.len()];
    let mut path: Vec<QuoteHop> = Vec::with_capacity(MAX_SWAP_HOPS);

    #[allow(clippy::too_many_arguments)]
    fn dfs(
        pools: &[PoolRecord],
        cur_token: &str,
        target: &str,
        cur_amt: u128,
        initial_token: &str,
        initial_amt: u128,
        has_referrer: bool,
        visited: &mut [bool],
        path: &mut Vec<QuoteHop>,
        best: &mut Option<SwapQuote>,
    ) {
        if path.len() >= MAX_SWAP_HOPS {
            return;
        }
        for (idx, pool) in pools.iter().enumerate() {
            if visited[idx] {
                continue;
            }
            let (next_token, res_in, res_out) = if pool.token_a == cur_token {
                (&pool.token_b, pool.reserve_a, pool.reserve_b)
            } else if pool.token_b == cur_token {
                (&pool.token_a, pool.reserve_b, pool.reserve_a)
            } else {
                continue;
            };

            let take_ref = path.is_empty() && has_referrer;
            let Ok(hop) =
                compute_swap_hop(res_in, res_out, cur_amt, pool.total_fee_bps, take_ref)
            else {
                continue;
            };

            path.push(QuoteHop {
                pool_id: pool.pool_id.clone(),
                token_in: cur_token.to_string(),
                token_out: next_token.clone(),
                amount_in: cur_amt,
                amount_out: hop.amount_out,
                total_fee: hop.total_fee,
                referrer_fee: hop.referrer_fee,
                lp_fee: hop.lp_fee,
                total_fee_bps: pool.total_fee_bps,
            });
            visited[idx] = true;

            if next_token == target {
                let better = match best {
                    None => true,
                    Some(b) => {
                        hop.amount_out > b.amount_out
                            || (hop.amount_out == b.amount_out && path.len() < b.route.len())
                    }
                };
                if better {
                    *best = Some(SwapQuote {
                        token_in: initial_token.to_string(),
                        token_out: target.to_string(),
                        amount_in: initial_amt,
                        amount_out: hop.amount_out,
                        referrer_fee: path[0].referrer_fee,
                        route: path.iter().map(|h| h.pool_id.clone()).collect(),
                        hops: path.clone(),
                    });
                }
            } else {
                dfs(
                    pools,
                    next_token,
                    target,
                    hop.amount_out,
                    initial_token,
                    initial_amt,
                    has_referrer,
                    visited,
                    path,
                    best,
                );
            }

            visited[idx] = false;
            path.pop();
        }
    }

    dfs(
        pools,
        token_in,
        token_out,
        amount_in,
        token_in,
        amount_in,
        has_referrer,
        &mut visited_pools,
        &mut path,
        &mut best,
    );
    best
}
