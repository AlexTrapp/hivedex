//! Hardened 1..=3 hop AMM quote router using token adjacency indexing,
//! final-hop target pruning, visited-token tracking, and a hard DFS edge budget.

use std::collections::{BTreeMap, BTreeSet};

use hivedex_protocol::{compute_swap_hop, u128_str, MAX_SWAP_HOPS};
use serde::{Deserialize, Serialize};

use crate::state::PoolRecord;

/// Hard cap on DFS edge evaluations per quote request to prevent CPU DoS on dense graphs.
const MAX_DFS_EXPANSIONS: usize = 10_000;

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

    // Build O(P) adjacency map: token -> pool indices.
    let mut adj: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (idx, p) in pools.iter().enumerate() {
        if p.reserve_a == 0 || p.reserve_b == 0 {
            continue;
        }
        adj.entry(p.token_a.as_str()).or_default().push(idx);
        adj.entry(p.token_b.as_str()).or_default().push(idx);
    }

    // Fast-fail if either endpoint is disconnected.
    if !adj.contains_key(token_in) || !adj.contains_key(token_out) {
        return None;
    }

    let mut best: Option<SwapQuote> = None;
    let mut visited_pools = vec![false; pools.len()];
    let mut visited_tokens: BTreeSet<&str> = BTreeSet::new();
    visited_tokens.insert(token_in);
    let mut path: Vec<QuoteHop> = Vec::with_capacity(MAX_SWAP_HOPS);
    let mut expansions: usize = 0;

    #[allow(clippy::too_many_arguments)]
    fn dfs<'a>(
        pools: &'a [PoolRecord],
        adj: &BTreeMap<&'a str, Vec<usize>>,
        cur_token: &'a str,
        target: &'a str,
        cur_amt: u128,
        initial_token: &str,
        initial_amt: u128,
        has_referrer: bool,
        visited_pools: &mut [bool],
        visited_tokens: &mut BTreeSet<&'a str>,
        path: &mut Vec<QuoteHop>,
        best: &mut Option<SwapQuote>,
        expansions: &mut usize,
    ) {
        if path.len() >= MAX_SWAP_HOPS || *expansions >= MAX_DFS_EXPANSIONS {
            return;
        }
        let Some(neighbors) = adj.get(cur_token) else {
            return;
        };
        let is_last_hop = path.len() + 1 == MAX_SWAP_HOPS;

        for &idx in neighbors {
            if *expansions >= MAX_DFS_EXPANSIONS {
                return;
            }
            if visited_pools[idx] {
                continue;
            }
            let pool = &pools[idx];
            let (next_token, res_in, res_out) = if pool.token_a == cur_token {
                (pool.token_b.as_str(), pool.reserve_a, pool.reserve_b)
            } else {
                (pool.token_a.as_str(), pool.reserve_b, pool.reserve_a)
            };

            // Final-hop target pruning & cycle avoidance before doing any U256 math or allocation.
            if is_last_hop && next_token != target {
                continue;
            }
            if visited_tokens.contains(next_token) {
                continue;
            }

            *expansions += 1;
            let take_ref = path.is_empty() && has_referrer;
            let Ok(hop) =
                compute_swap_hop(res_in, res_out, cur_amt, pool.total_fee_bps, take_ref)
            else {
                continue;
            };

            path.push(QuoteHop {
                pool_id: pool.pool_id.clone(),
                token_in: cur_token.to_string(),
                token_out: next_token.to_string(),
                amount_in: cur_amt,
                amount_out: hop.amount_out,
                total_fee: hop.total_fee,
                referrer_fee: hop.referrer_fee,
                lp_fee: hop.lp_fee,
                total_fee_bps: pool.total_fee_bps,
            });
            visited_pools[idx] = true;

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
                visited_tokens.insert(next_token);
                dfs(
                    pools,
                    adj,
                    next_token,
                    target,
                    hop.amount_out,
                    initial_token,
                    initial_amt,
                    has_referrer,
                    visited_pools,
                    visited_tokens,
                    path,
                    best,
                    expansions,
                );
                visited_tokens.remove(next_token);
            }

            visited_pools[idx] = false;
            path.pop();
        }
    }

    dfs(
        pools,
        &adj,
        token_in,
        token_out,
        amount_in,
        token_in,
        amount_in,
        has_referrer,
        &mut visited_pools,
        &mut visited_tokens,
        &mut path,
        &mut best,
        &mut expansions,
    );
    best
}
