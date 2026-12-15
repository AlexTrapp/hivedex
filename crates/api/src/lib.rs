use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use hivedex_engine::{quote_best_route, CandleInterval, Engine, EngineError, OrderStatus};
use hivedex_protocol::{L1Asset, SYMBOL_RESERVE_HIVE_RAW, TOKEN_CREATE_FEE_ACCOUNT};
use serde::Deserialize;
use serde_json::json;
use tower::limit::ConcurrencyLimitLayer;
use tower_http::cors::CorsLayer;
use tower_http::timeout::TimeoutLayer;
use tower_http::trace::TraceLayer;
use tracing::error;

#[derive(Clone)]
pub struct AppState {
    pub engine: Arc<Engine>,
    pub chain_lib: Arc<AtomicU64>,
}

pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/", get(health))
        .route("/health", get(health))
        .route("/v1/status", get(status))
        .route("/v1/state-root/{block}", get(get_state_root_at))
        .route("/v1/tokens", get(list_tokens))
        .route("/v1/tokens/{symbol}", get(get_token))
        .route("/v1/stakers/{symbol}", get(list_stakers))
        .route("/v1/balances/{account}", get(get_balances))
        .route("/v1/pools", get(list_pools))
        .route("/v1/pools/{pool_id}", get(get_pool))
        .route("/v1/pools/{pool_id}/candles", get(list_pool_candles))
        .route("/v1/quote", get(get_quote))
        .route("/v1/orders", get(list_orders))
        .route("/v1/vaults", get(list_vaults))
        .route("/v1/vaults/{symbol}/withdrawals", get(list_withdrawals))
        .route("/v1/nodes", get(list_nodes))
        .route("/v1/events", get(list_events))
        .route("/v1/txs", get(list_txs))
        .route("/v1/tx/{tx_id}", get(get_tx))
        .layer(ConcurrencyLimitLayer::new(64))
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            Duration::from_secs(5),
        ))
        .layer(CorsLayer::permissive())
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

fn api_err(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    (
        status,
        Json(json!({
            "ok": false,
            "error": {
                "code": code,
                "message": message.into(),
            }
        })),
    )
        .into_response()
}

fn internal_err(ctx: &'static str, err: impl std::fmt::Display) -> Response {
    error!(context = ctx, error = %err, "hivedex api internal error");
    api_err(
        StatusCode::INTERNAL_SERVER_ERROR,
        "ENGINE_ERROR",
        "internal engine error",
    )
}

async fn run_engine<T, F>(ctx: &'static str, engine: Arc<Engine>, f: F) -> Result<T, Response>
where
    T: Send + 'static,
    F: FnOnce(&Engine) -> Result<T, EngineError> + Send + 'static,
{
    match tokio::task::spawn_blocking(move || f(&engine)).await {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => Err(internal_err(ctx, e)),
        Err(e) => Err(internal_err(ctx, e)),
    }
}

async fn health(State(st): State<AppState>) -> Response {
    match run_engine("health", Arc::clone(&st.engine), |e| e.status()).await {
        Ok(s) => {
            let lib = st.chain_lib.load(Ordering::Relaxed);
            Json(json!({
                "ok": true,
                "protocol_id": s.protocol_id,
                "version": s.version,
                "synced_block": s.synced_block,
                "chain_lib": lib,
                "blocks_behind": lib.saturating_sub(s.synced_block),
                "state_root": s.state_root,
            }))
            .into_response()
        }
        Err(resp) => resp,
    }
}

async fn status(State(st): State<AppState>) -> Response {
    match run_engine("status", Arc::clone(&st.engine), |e| e.status()).await {
        Ok(s) => {
            let lib = st.chain_lib.load(Ordering::Relaxed);
            Json(json!({
                "ok": true,
                "protocol_id": s.protocol_id,
                "version": s.version,
                "genesis_block": s.genesis_block,
                "synced_block": s.synced_block,
                "chain_lib": lib,
                "blocks_behind": lib.saturating_sub(s.synced_block),
                "state_root": s.state_root,
                "checkpoint_root": s.checkpoint_root,
                "op_count": s.op_count,
                "history_days": st.engine.history_days(),
                "archive_mode": st.engine.history_days() == 0,
                "token_create_fee_hive_raw": SYMBOL_RESERVE_HIVE_RAW.to_string(),
                "token_create_fee_account": TOKEN_CREATE_FEE_ACCOUNT,
            }))
            .into_response()
        }
        Err(resp) => resp,
    }
}

async fn get_state_root_at(State(st): State<AppState>, Path(block): Path<u64>) -> Response {
    match run_engine("state_root", Arc::clone(&st.engine), move |e| {
        e.get_state_root_at(block)
    })
    .await
    {
        Ok(Some(root)) => Json(json!({
            "ok": true,
            "block": block,
            "state_root": root,
        }))
        .into_response(),
        Ok(None) => api_err(
            StatusCode::NOT_FOUND,
            "NOT_FOUND",
            format!("state_root for block {block} not available"),
        ),
        Err(resp) => resp,
    }
}

#[derive(Deserialize)]
struct PageQuery {
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    offset: Option<usize>,
}

async fn list_tokens(State(st): State<AppState>, Query(q): Query<PageQuery>) -> Response {
    let limit = q.limit.unwrap_or(200).clamp(1, 200);
    let offset = q.offset.unwrap_or(0);
    match run_engine("list_tokens", Arc::clone(&st.engine), move |e| {
        e.list_tokens_paginated(limit, offset)
    })
    .await
    {
        Ok(tokens) => Json(json!({ "ok": true, "tokens": tokens })).into_response(),
        Err(resp) => resp,
    }
}

async fn get_token(State(st): State<AppState>, Path(symbol): Path<String>) -> Response {
    let sym = symbol.to_ascii_uppercase();
    let sym_clone = sym.clone();
    match run_engine("get_token", Arc::clone(&st.engine), move |e| {
        let tok = e.get_token(&sym_clone)?;
        let vault = if tok.is_some() {
            e.get_vault(&sym_clone)?
        } else {
            None
        };
        Ok((tok, vault))
    })
    .await
    {
        Ok((Some(token), vault)) => {
            let vault_info = vault.map(|(v, l2_supply, solvent)| {
                json!({
                    "vault": v,
                    "l2_supply": l2_supply.to_string(),
                    "solvent": solvent,
                })
            });
            Json(json!({ "ok": true, "token": token, "vault": vault_info })).into_response()
        }
        Ok((None, _)) => api_err(StatusCode::NOT_FOUND, "NOT_FOUND", "token not found"),
        Err(resp) => resp,
    }
}

async fn list_stakers(
    State(st): State<AppState>,
    Path(symbol): Path<String>,
    Query(q): Query<PageQuery>,
) -> Response {
    let sym = symbol.to_ascii_uppercase();
    let sym_resp = sym.clone();
    let limit = q.limit.unwrap_or(200).clamp(1, 500);
    let offset = q.offset.unwrap_or(0);
    match run_engine("list_stakers", Arc::clone(&st.engine), move |e| {
        e.list_symbol_stakers(&sym, limit, offset)
    })
    .await
    {
        Ok(stakers) => Json(json!({ "ok": true, "symbol": sym_resp, "stakers": stakers })).into_response(),
        Err(resp) => resp,
    }
}

async fn get_balances(State(st): State<AppState>, Path(account): Path<String>) -> Response {
    let acct = account.to_ascii_lowercase();
    let acct_clone = acct.clone();
    match run_engine("get_balances", Arc::clone(&st.engine), move |e| {
        let balances = e.list_account_balances(&acct_clone)?;
        let staked = e.list_account_staked(&acct_clone)?;
        let delegated_out = e.list_account_delegated_out(&acct_clone)?;
        let delegated_in = e.list_account_delegated_in(&acct_clone)?;
        let pending_unstake = e.list_account_pending_unstake_totals(&acct_clone)?;
        let pending_unstakes = e.list_account_pending_unstakes(&acct_clone, 50)?;
        let lp_shares = e.list_account_lp_shares(&acct_clone)?;
        Ok((
            balances,
            staked,
            delegated_out,
            delegated_in,
            pending_unstake,
            pending_unstakes,
            lp_shares,
        ))
    })
    .await
    {
        Ok((
            balances_raw,
            staked_raw,
            del_out_raw,
            del_in_raw,
            pu_raw,
            pending_unstakes,
            lp_raw,
        )) => {
            let to_str_map = |m: BTreeMap<String, u128>| {
                m.into_iter()
                    .map(|(k, v)| (k, v.to_string()))
                    .collect::<BTreeMap<_, _>>()
            };
            Json(json!({
                "ok": true,
                "account": acct,
                "balances": to_str_map(balances_raw),
                "staked": to_str_map(staked_raw),
                "delegated_out": to_str_map(del_out_raw),
                "delegated_in": to_str_map(del_in_raw),
                "pending_unstake": to_str_map(pu_raw),
                "pending_unstakes": pending_unstakes,
                "lp_shares": to_str_map(lp_raw),
            }))
            .into_response()
        }
        Err(resp) => resp,
    }
}

async fn list_pools(State(st): State<AppState>, Query(q): Query<PageQuery>) -> Response {
    let limit = q.limit.unwrap_or(200).clamp(1, 200);
    let offset = q.offset.unwrap_or(0);
    match run_engine("list_pools", Arc::clone(&st.engine), move |e| {
        e.list_pools_paginated(limit, offset)
    })
    .await
    {
        Ok(pools) => Json(json!({ "ok": true, "pools": pools })).into_response(),
        Err(resp) => resp,
    }
}

async fn get_pool(State(st): State<AppState>, Path(pool_id): Path<String>) -> Response {
    let pid = pool_id.to_ascii_uppercase();
    match run_engine("get_pool", Arc::clone(&st.engine), move |e| e.get_pool(&pid)).await {
        Ok(Some(pool)) => Json(json!({ "ok": true, "pool": pool })).into_response(),
        Ok(None) => api_err(StatusCode::NOT_FOUND, "NOT_FOUND", "pool not found"),
        Err(resp) => resp,
    }
}

#[derive(Deserialize)]
struct CandlesQuery {
    #[serde(default)]
    interval: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

async fn list_pool_candles(
    State(st): State<AppState>,
    Path(pool_id): Path<String>,
    Query(q): Query<CandlesQuery>,
) -> Response {
    let pid = pool_id.to_ascii_uppercase();
    let pid_resp = pid.clone();
    let iv_str = q.interval.as_deref().unwrap_or("1h");
    let Some(interval) = CandleInterval::parse_str(iv_str) else {
        return api_err(
            StatusCode::BAD_REQUEST,
            "INVALID_INTERVAL",
            "interval must be one of: 5m, 15m, 1h, 4h, 1d",
        );
    };
    let limit = q.limit.unwrap_or(200).clamp(1, 500);
    match run_engine("list_pool_candles", Arc::clone(&st.engine), move |e| {
        e.list_pool_candles(&pid, interval, limit)
    })
    .await
    {
        Ok(candles) => Json(json!({
            "ok": true,
            "pool_id": pid_resp,
            "interval": interval.as_str(),
            "candles": candles,
        }))
        .into_response(),
        Err(resp) => resp,
    }
}

#[derive(Deserialize)]
struct QuoteQuery {
    from: String,
    to: String,
    amount: String,
    #[serde(default)]
    fee_to: Option<String>,
}

async fn get_quote(State(st): State<AppState>, Query(q): Query<QuoteQuery>) -> Response {
    let Ok(amount_in) = q.amount.parse::<u128>() else {
        return api_err(
            StatusCode::BAD_REQUEST,
            "INVALID_AMOUNT",
            "amount must be u128 base units",
        );
    };
    if amount_in == 0 {
        return api_err(StatusCode::BAD_REQUEST, "INVALID_AMOUNT", "amount must be > 0");
    }
    let from = q.from.to_ascii_uppercase();
    let to = q.to.to_ascii_uppercase();
    let has_ref = q
        .fee_to
        .as_deref()
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);

    match run_engine("get_quote", Arc::clone(&st.engine), move |e| {
        let pools = e.list_pools()?;
        Ok(quote_best_route(&pools, &from, &to, amount_in, has_ref))
    })
    .await
    {
        Ok(Some(quote)) => Json(json!({ "ok": true, "quote": quote })).into_response(),
        Ok(None) => api_err(StatusCode::NOT_FOUND, "NO_ROUTE", "no swap route found"),
        Err(resp) => resp,
    }
}

#[derive(Deserialize)]
struct OrdersQuery {
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    asset: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

async fn list_orders(State(st): State<AppState>, Query(q): Query<OrdersQuery>) -> Response {
    let tok = q.token.map(|s| s.to_ascii_uppercase());
    let asset = match q.asset.as_deref() {
        None => None,
        Some(s) => match L1Asset::parse_str(&s.to_ascii_uppercase()) {
            Ok(a) => Some(a),
            Err(_) => return api_err(StatusCode::BAD_REQUEST, "INVALID_ASSET", "asset must be HIVE or HBD"),
        },
    };
    let status = match q.status.as_deref() {
        None => Some(OrderStatus::Open),
        Some("all") => None,
        Some("open") => Some(OrderStatus::Open),
        Some("filled") => Some(OrderStatus::Filled),
        Some("cancelled") => Some(OrderStatus::Cancelled),
        Some("expired") => Some(OrderStatus::Expired),
        Some(_) => {
            return api_err(
                StatusCode::BAD_REQUEST,
                "INVALID_STATUS",
                "status must be open, filled, cancelled, expired, or all",
            )
        }
    };
    let limit = q.limit.unwrap_or(100).clamp(1, 200);

    match run_engine("list_orders", Arc::clone(&st.engine), move |e| {
        let orders = e.list_orders(tok.as_deref(), asset, status, limit)?;
        let active_claims = e.list_active_claims(tok.as_deref(), asset, limit)?;
        Ok((orders, active_claims))
    })
    .await
    {
        Ok((orders, active_claims)) => Json(json!({
            "ok": true,
            "orders": orders,
            "active_claims": active_claims,
        }))
        .into_response(),
        Err(resp) => resp,
    }
}

async fn list_vaults(State(st): State<AppState>) -> Response {
    match run_engine("list_vaults", Arc::clone(&st.engine), |e| e.list_vaults()).await {
        Ok(vaults) => {
            let items: Vec<_> = vaults
                .into_iter()
                .map(|(v, l2_supply, solvent)| {
                    let avg_payout_blocks = v.total_payout_blocks.checked_div(v.fulfilled_count);
                    json!({
                        "vault": v,
                        "l2_supply": l2_supply.to_string(),
                        "solvent": solvent,
                        "avg_payout_blocks": avg_payout_blocks,
                    })
                })
                .collect();
            Json(json!({ "ok": true, "vaults": items })).into_response()
        }
        Err(resp) => resp,
    }
}

#[derive(Deserialize)]
struct LimitQuery {
    #[serde(default)]
    limit: Option<usize>,
}

async fn list_withdrawals(
    State(st): State<AppState>,
    Path(symbol): Path<String>,
    Query(q): Query<LimitQuery>,
) -> Response {
    let sym = symbol.to_ascii_uppercase();
    let sym_resp = sym.clone();
    let limit = q.limit.unwrap_or(100).clamp(1, 200);
    match run_engine("list_withdrawals", Arc::clone(&st.engine), move |e| {
        e.list_withdrawals(&sym, limit)
    })
    .await
    {
        Ok(w) => Json(json!({ "ok": true, "symbol": sym_resp, "withdrawals": w })).into_response(),
        Err(resp) => resp,
    }
}

async fn list_nodes(State(st): State<AppState>) -> Response {
    match run_engine("list_nodes", Arc::clone(&st.engine), |e| e.list_nodes()).await {
        Ok(nodes) => Json(json!({ "ok": true, "nodes": nodes })).into_response(),
        Err(resp) => resp,
    }
}

#[derive(Deserialize)]
struct EventsQuery {
    #[serde(default)]
    account: Option<String>,
    #[serde(default)]
    block: Option<u64>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    tx_id: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

async fn list_events(State(st): State<AppState>, Query(q): Query<EventsQuery>) -> Response {
    let acct = q.account.map(|s| s.to_ascii_lowercase());
    let kind = q.kind.map(|s| s.to_ascii_lowercase());
    let tx_id = q.tx_id;
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let block = q.block;
    match run_engine("list_events", Arc::clone(&st.engine), move |e| {
        e.list_events_filtered(acct.as_deref(), block, kind.as_deref(), tx_id.as_deref(), limit)
    })
    .await
    {
        Ok(events) => Json(json!({ "ok": true, "events": events })).into_response(),
        Err(resp) => resp,
    }
}

#[derive(Deserialize)]
struct TxsQuery {
    #[serde(default)]
    block: Option<u64>,
    #[serde(default)]
    limit: Option<usize>,
}

async fn list_txs(State(st): State<AppState>, Query(q): Query<TxsQuery>) -> Response {
    let limit = q.limit.unwrap_or(30).clamp(1, 100);
    let block = q.block;
    match run_engine("list_txs", Arc::clone(&st.engine), move |e| {
        e.list_recent_txs(block, limit)
    })
    .await
    {
        Ok(txs) => Json(json!({ "ok": true, "txs": txs })).into_response(),
        Err(resp) => resp,
    }
}

async fn get_tx(State(st): State<AppState>, Path(tx_id): Path<String>) -> Response {
    let tx_resp = tx_id.clone();
    match run_engine("get_tx", Arc::clone(&st.engine), move |e| {
        e.get_tx_results(&tx_id)
    })
    .await
    {
        Ok(Some(results)) => {
            Json(json!({ "ok": true, "tx_id": tx_resp, "results": results })).into_response()
        }
        Ok(None) => api_err(StatusCode::NOT_FOUND, "NOT_FOUND", "tx not indexed"),
        Err(resp) => resp,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use hivedex_protocol::*;
    use http_body_util::BodyExt;
    use tempfile::tempdir;
    use tower::ServiceExt;

    async fn get_json(app: &Router, uri: &str) -> (StatusCode, serde_json::Value) {
        let resp = app
            .clone()
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        (status, v)
    }

    #[tokio::test]
    async fn api_endpoints_serve_indexed_state() {
        let dir = tempdir().unwrap();
        let engine = Arc::new(Engine::open(dir.path().join("api.redb"), 100).unwrap());
        let blk = HiveBlock {
            block_num: 100,
            block_id: format!("{:040x}", 100u64),
            previous: format!("{:040x}", 99u64),
            timestamp: "2026-12-14T18:00:00".into(),
            witness: "w1".into(),
            transactions: vec![HiveTransaction {
                tx_id: "tx_init".into(),
                operations: vec![
                    HiveOperation::Transfer(L1TransferOp {
                        from: "alice".into(),
                        to: TOKEN_CREATE_FEE_ACCOUNT.into(),
                        amount_raw: SYMBOL_RESERVE_HIVE_RAW,
                        asset: L1Asset::Hive,
                        memo: "hivedex:reserve:AAA".into(),
                    }),
                    HiveOperation::CustomJson(CustomJsonOp {
                        id: PROTOCOL_ID.into(),
                        required_auths: vec!["alice".into()],
                        required_posting_auths: vec![],
                        json: r#"{"op":"token.create","symbol":"AAA","precision":3,"max_supply":"10000000","mintable":true,"mode":"standard","unstake_cooldown_blocks":1200}"#.into(),
                    }),
                    HiveOperation::CustomJson(CustomJsonOp {
                        id: PROTOCOL_ID.into(),
                        required_auths: vec!["alice".into()],
                        required_posting_auths: vec![],
                        json: r#"{"op":"token.issue","symbol":"AAA","to":"alice","amount":"500000"}"#.into(),
                    }),
                    HiveOperation::Transfer(L1TransferOp {
                        from: "alice".into(),
                        to: TOKEN_CREATE_FEE_ACCOUNT.into(),
                        amount_raw: SYMBOL_RESERVE_HIVE_RAW,
                        asset: L1Asset::Hive,
                        memo: "hivedex:reserve:BBB".into(),
                    }),
                    HiveOperation::CustomJson(CustomJsonOp {
                        id: PROTOCOL_ID.into(),
                        required_auths: vec!["alice".into()],
                        required_posting_auths: vec![],
                        json: r#"{"op":"token.create","symbol":"BBB","precision":3,"max_supply":"10000000","mintable":true,"mode":"standard"}"#.into(),
                    }),
                    HiveOperation::CustomJson(CustomJsonOp {
                        id: PROTOCOL_ID.into(),
                        required_auths: vec!["alice".into()],
                        required_posting_auths: vec![],
                        json: r#"{"op":"token.issue","symbol":"BBB","to":"alice","amount":"500000"}"#.into(),
                    }),
                    HiveOperation::CustomJson(CustomJsonOp {
                        id: PROTOCOL_ID.into(),
                        required_auths: vec!["alice".into()],
                        required_posting_auths: vec![],
                        json: r#"{"op":"pool.create","token_a":"AAA","token_b":"BBB","amount_a":"100000","amount_b":"200000","total_fee_bps":50}"#.into(),
                    }),
                    HiveOperation::CustomJson(CustomJsonOp {
                        id: PROTOCOL_ID.into(),
                        required_auths: vec!["alice".into()],
                        required_posting_auths: vec![],
                        json: r#"{"op":"token.stake","symbol":"AAA","amount":"50000"}"#.into(),
                    }),
                ],
            }],
        };
        engine.apply_block(&blk).unwrap();

        let app = build_router(AppState {
            engine,
            chain_lib: Arc::new(AtomicU64::new(100)),
        });

        let (st, v) = get_json(&app, "/v1/status").await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v["synced_block"], 100);
        assert_eq!(v["blocks_behind"], 0);
        assert_eq!(v["token_create_fee_hive_raw"], "1000");
        assert_eq!(v["token_create_fee_account"], "hive-swap-fees");
        let root_100 = v["state_root"].as_str().unwrap().to_string();

        let (st, v) = get_json(&app, "/v1/state-root/100").await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v["state_root"], root_100);

        let (st, v) = get_json(&app, "/v1/tokens?limit=1&offset=1").await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v["tokens"].as_array().unwrap().len(), 1);
        assert_eq!(v["tokens"][0]["symbol"], "BBB");

        let (st, v) = get_json(&app, "/v1/balances/alice").await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v["balances"]["AAA"], "350000");
        assert_eq!(v["staked"]["AAA"], "50000");

        let (st, v) = get_json(&app, "/v1/stakers/AAA").await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v["stakers"][0]["account"], "alice");
        assert_eq!(v["stakers"][0]["effective_stake"], "50000");

        let (st, v) = get_json(&app, "/v1/quote?from=AAA&to=BBB&amount=10000&fee_to=hive-swap-fees").await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v["quote"]["referrer_fee"], "25");
        assert_eq!(v["quote"]["route"][0], "AAA:BBB:50");

        let (st, v) = get_json(&app, "/v1/pools/AAA:BBB:50/candles?interval=5m").await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v["interval"], "5m");
        assert!(v["candles"].is_array());

        let (st, v) = get_json(&app, "/v1/tx/tx_init").await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v["results"].as_array().unwrap().len(), 8);

        let (st, v) = get_json(&app, "/v1/txs?limit=10").await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v["txs"].as_array().unwrap().len(), 1);
        assert_eq!(v["txs"][0]["tx_id"], "tx_init");
        assert_eq!(v["txs"][0]["ok_count"], 8);
    }

    #[tokio::test]
    async fn node_announce_posting_auth_is_non_consensus_and_queryable() {
        let dir1 = tempdir().unwrap();
        let dir2 = tempdir().unwrap();
        let e1 = Arc::new(Engine::open(dir1.path().join("n1.redb"), 100).unwrap());
        let e2 = Engine::open(dir2.path().join("n2.redb"), 100).unwrap();

        let blk_announce = HiveBlock {
            block_num: 100,
            block_id: format!("{:040x}", 100u64),
            previous: format!("{:040x}", 99u64),
            timestamp: "2026-12-14T18:00:00".into(),
            witness: "w1".into(),
            transactions: vec![HiveTransaction {
                tx_id: "tx_node_1".into(),
                operations: vec![HiveOperation::CustomJson(CustomJsonOp {
                    id: PROTOCOL_ID.into(),
                    required_auths: vec![],
                    required_posting_auths: vec!["cryptognome".into()],
                    json: r#"{"op":"node.announce","url":"https://rpc.hive-swap.com/","label":"HiveSwap Official","region":"US-East","archive":false}"#.into(),
                })],
            }],
        };
        let blk_empty = HiveBlock {
            transactions: vec![],
            ..blk_announce.clone()
        };

        e1.apply_block(&blk_announce).unwrap();
        e2.apply_block(&blk_empty).unwrap();
        // Zero hardfork: state_root is identical with or without node.announce
        assert_eq!(e1.status().unwrap().state_root, e2.status().unwrap().state_root);

        let app = build_router(AppState {
            engine: Arc::clone(&e1),
            chain_lib: Arc::new(AtomicU64::new(100)),
        });

        let (st, v) = get_json(&app, "/v1/nodes").await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v["nodes"].as_array().unwrap().len(), 1);
        assert_eq!(v["nodes"][0]["account"], "cryptognome");
        assert_eq!(v["nodes"][0]["url"], "https://rpc.hive-swap.com");
        assert_eq!(v["nodes"][0]["label"], "HiveSwap Official");

        let (st, v) = get_json(&app, "/v1/events?kind=node.announced&tx_id=tx_node_1").await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v["events"].as_array().unwrap().len(), 1);

        // Remove node at block 101
        let blk_remove = HiveBlock {
            block_num: 101,
            block_id: format!("{:040x}", 101u64),
            previous: format!("{:040x}", 100u64),
            timestamp: "2026-12-14T18:00:03".into(),
            witness: "w1".into(),
            transactions: vec![HiveTransaction {
                tx_id: "tx_node_2".into(),
                operations: vec![HiveOperation::CustomJson(CustomJsonOp {
                    id: PROTOCOL_ID.into(),
                    required_auths: vec![],
                    required_posting_auths: vec!["cryptognome".into()],
                    json: r#"{"op":"node.remove"}"#.into(),
                })],
            }],
        };
        e1.apply_block(&blk_remove).unwrap();
        let (st, v) = get_json(&app, "/v1/nodes").await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v["nodes"].as_array().unwrap().len(), 0);
    }
}
