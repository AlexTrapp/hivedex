use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use hivedex_engine::{quote_best_route, Engine, OrderStatus};
use hivedex_protocol::{L1Asset, SYMBOL_RESERVE_HIVE_RAW};
use serde::Deserialize;
use serde_json::json;
use tower_http::cors::CorsLayer;
use tower_http::trace::TraceLayer;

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
        .route("/v1/tokens", get(list_tokens))
        .route("/v1/tokens/{symbol}", get(get_token))
        .route("/v1/balances/{account}", get(get_balances))
        .route("/v1/pools", get(list_pools))
        .route("/v1/pools/{pool_id}", get(get_pool))
        .route("/v1/quote", get(get_quote))
        .route("/v1/orders", get(list_orders))
        .route("/v1/vaults", get(list_vaults))
        .route("/v1/vaults/{symbol}/withdrawals", get(list_withdrawals))
        .route("/v1/nodes", get(list_nodes))
        .route("/v1/rewards/recipient", get(get_reward_recipient))
        .route("/v1/events", get(list_events))
        .route("/v1/tx/{tx_id}", get(get_tx))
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

async fn health(State(st): State<AppState>) -> Response {
    match st.engine.status() {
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
        Err(e) => api_err(StatusCode::INTERNAL_SERVER_ERROR, "ENGINE_ERROR", e.to_string()),
    }
}

async fn status(State(st): State<AppState>) -> Response {
    match st.engine.status() {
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
            }))
            .into_response()
        }
        Err(e) => api_err(StatusCode::INTERNAL_SERVER_ERROR, "ENGINE_ERROR", e.to_string()),
    }
}

async fn list_tokens(State(st): State<AppState>) -> Response {
    match st.engine.list_tokens() {
        Ok(tokens) => Json(json!({ "ok": true, "tokens": tokens })).into_response(),
        Err(e) => api_err(StatusCode::INTERNAL_SERVER_ERROR, "ENGINE_ERROR", e.to_string()),
    }
}

async fn get_token(State(st): State<AppState>, Path(symbol): Path<String>) -> Response {
    let sym = symbol.to_ascii_uppercase();
    match st.engine.get_token(&sym) {
        Ok(Some(token)) => {
            let vault_info = st
                .engine
                .list_vaults()
                .ok()
                .and_then(|vs| vs.into_iter().find(|(v, _, _)| v.symbol == sym))
                .map(|(v, l2_supply, solvent)| {
                    json!({
                        "vault": v,
                        "l2_supply": l2_supply.to_string(),
                        "solvent": solvent,
                    })
                });
            Json(json!({ "ok": true, "token": token, "vault": vault_info })).into_response()
        }
        Ok(None) => api_err(StatusCode::NOT_FOUND, "NOT_FOUND", format!("token {sym} not found")),
        Err(e) => api_err(StatusCode::INTERNAL_SERVER_ERROR, "ENGINE_ERROR", e.to_string()),
    }
}

async fn get_balances(State(st): State<AppState>, Path(account): Path<String>) -> Response {
    let acct = account.to_ascii_lowercase();
    let balances = match st.engine.list_account_balances(&acct) {
        Ok(b) => b
            .into_iter()
            .map(|(k, v)| (k, v.to_string()))
            .collect::<BTreeMap<_, _>>(),
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, "ENGINE_ERROR", e.to_string()),
    };
    let lp_shares = match st.engine.list_account_lp_shares(&acct) {
        Ok(b) => b
            .into_iter()
            .map(|(k, v)| (k, v.to_string()))
            .collect::<BTreeMap<_, _>>(),
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, "ENGINE_ERROR", e.to_string()),
    };
    Json(json!({
        "ok": true,
        "account": acct,
        "balances": balances,
        "lp_shares": lp_shares,
    }))
    .into_response()
}

async fn list_pools(State(st): State<AppState>) -> Response {
    match st.engine.list_pools() {
        Ok(pools) => Json(json!({ "ok": true, "pools": pools })).into_response(),
        Err(e) => api_err(StatusCode::INTERNAL_SERVER_ERROR, "ENGINE_ERROR", e.to_string()),
    }
}

async fn get_pool(State(st): State<AppState>, Path(pool_id): Path<String>) -> Response {
    let pid = pool_id.to_ascii_uppercase();
    match st.engine.get_pool(&pid) {
        Ok(Some(pool)) => Json(json!({ "ok": true, "pool": pool })).into_response(),
        Ok(None) => api_err(StatusCode::NOT_FOUND, "NOT_FOUND", format!("pool {pid} not found")),
        Err(e) => api_err(StatusCode::INTERNAL_SERVER_ERROR, "ENGINE_ERROR", e.to_string()),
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
        return api_err(StatusCode::BAD_REQUEST, "INVALID_AMOUNT", "amount must be u128 base units");
    };
    let pools = match st.engine.list_pools() {
        Ok(p) => p,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, "ENGINE_ERROR", e.to_string()),
    };
    let from = q.from.to_ascii_uppercase();
    let to = q.to.to_ascii_uppercase();
    let has_ref = q
        .fee_to
        .as_deref()
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);

    match quote_best_route(&pools, &from, &to, amount_in, has_ref) {
        Some(quote) => Json(json!({ "ok": true, "quote": quote })).into_response(),
        None => api_err(
            StatusCode::NOT_FOUND,
            "NO_ROUTE",
            format!("no swap route found from {from} to {to}"),
        ),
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
}

async fn list_orders(State(st): State<AppState>, Query(q): Query<OrdersQuery>) -> Response {
    let tok = q.token.map(|s| s.to_ascii_uppercase());
    let asset = match q.asset.as_deref() {
        None => None,
        Some(s) => match L1Asset::parse_str(&s.to_ascii_uppercase()) {
            Ok(a) => Some(a),
            Err(e) => return api_err(StatusCode::BAD_REQUEST, "INVALID_ASSET", e.to_string()),
        },
    };
    let status = match q.status.as_deref() {
        None => Some(OrderStatus::Open),
        Some("all") => None,
        Some("open") => Some(OrderStatus::Open),
        Some("filled") => Some(OrderStatus::Filled),
        Some("cancelled") => Some(OrderStatus::Cancelled),
        Some("expired") => Some(OrderStatus::Expired),
        Some(other) => {
            return api_err(
                StatusCode::BAD_REQUEST,
                "INVALID_STATUS",
                format!("unknown status {other}"),
            )
        }
    };
    let orders = match st.engine.list_orders(tok.as_deref(), asset, status) {
        Ok(o) => o,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, "ENGINE_ERROR", e.to_string()),
    };
    let active_claims = match st.engine.list_claims(None, true) {
        Ok(c) => c,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, "ENGINE_ERROR", e.to_string()),
    };
    Json(json!({
        "ok": true,
        "orders": orders,
        "active_claims": active_claims,
    }))
    .into_response()
}

async fn list_vaults(State(st): State<AppState>) -> Response {
    match st.engine.list_vaults() {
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
        Err(e) => api_err(StatusCode::INTERNAL_SERVER_ERROR, "ENGINE_ERROR", e.to_string()),
    }
}

async fn list_withdrawals(State(st): State<AppState>, Path(symbol): Path<String>) -> Response {
    let sym = symbol.to_ascii_uppercase();
    match st.engine.list_withdrawals(&sym) {
        Ok(w) => Json(json!({ "ok": true, "symbol": sym, "withdrawals": w })).into_response(),
        Err(e) => api_err(StatusCode::INTERNAL_SERVER_ERROR, "ENGINE_ERROR", e.to_string()),
    }
}

async fn list_nodes(State(st): State<AppState>) -> Response {
    match st.engine.list_indexers() {
        Ok(nodes) => {
            let items: Vec<_> = nodes
                .into_iter()
                .map(|(n, eligible)| {
                    json!({
                        "account": n.account,
                        "rpc_url": n.rpc_url,
                        "last_heartbeat_block": n.last_heartbeat_block,
                        "last_state_root": n.last_state_root,
                        "uptime_7d_epochs": n.heartbeat_epochs.len(),
                        "eligible_for_rewards": eligible,
                    })
                })
                .collect();
            Json(json!({ "ok": true, "nodes": items })).into_response()
        }
        Err(e) => api_err(StatusCode::INTERNAL_SERVER_ERROR, "ENGINE_ERROR", e.to_string()),
    }
}

async fn get_reward_recipient(State(st): State<AppState>) -> Response {
    match st.engine.reward_state() {
        Ok(rs) => Json(json!({
            "ok": true,
            "epoch": rs.epoch,
            "epoch_start_block": rs.epoch_start_block,
            "epoch_end_block": rs.epoch_end_block,
            "recipient": rs.recipient,
            "reserve_fee_hive_raw": SYMBOL_RESERVE_HIVE_RAW.to_string(),
            "total_hive_distributed": rs.total_hive_distributed.to_string(),
        }))
        .into_response(),
        Err(e) => api_err(StatusCode::INTERNAL_SERVER_ERROR, "ENGINE_ERROR", e.to_string()),
    }
}

#[derive(Deserialize)]
struct EventsQuery {
    #[serde(default)]
    account: Option<String>,
    #[serde(default)]
    block: Option<u64>,
    #[serde(default)]
    limit: Option<usize>,
}

async fn list_events(State(st): State<AppState>, Query(q): Query<EventsQuery>) -> Response {
    let acct = q.account.map(|s| s.to_ascii_lowercase());
    let limit = q.limit.unwrap_or(50);
    match st.engine.list_events(acct.as_deref(), q.block, limit) {
        Ok(events) => Json(json!({ "ok": true, "events": events })).into_response(),
        Err(e) => api_err(StatusCode::INTERNAL_SERVER_ERROR, "ENGINE_ERROR", e.to_string()),
    }
}

async fn get_tx(State(st): State<AppState>, Path(tx_id): Path<String>) -> Response {
    match st.engine.get_tx_results(&tx_id) {
        Ok(Some(results)) => Json(json!({ "ok": true, "tx_id": tx_id, "results": results })).into_response(),
        Ok(None) => api_err(StatusCode::NOT_FOUND, "NOT_FOUND", format!("tx {tx_id} not indexed")),
        Err(e) => api_err(StatusCode::INTERNAL_SERVER_ERROR, "ENGINE_ERROR", e.to_string()),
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
            block_id: "00000064abcd".into(),
            timestamp: "2026-12-14T18:00:00".into(),
            witness: "w1".into(),
            transactions: vec![HiveTransaction {
                tx_id: "tx_init".into(),
                operations: vec![
                    HiveOperation::Transfer(L1TransferOp {
                        from: "alice".into(),
                        to: "null".into(),
                        amount_raw: 50_000,
                        asset: L1Asset::Hive,
                        memo: "hivedex:reserve:AAA".into(),
                    }),
                    HiveOperation::CustomJson(CustomJsonOp {
                        id: PROTOCOL_ID.into(),
                        required_auths: vec!["alice".into()],
                        required_posting_auths: vec![],
                        json: r#"{"op":"token.create","symbol":"AAA","precision":3,"max_supply":"10000000","mintable":true,"mode":"standard"}"#.into(),
                    }),
                    HiveOperation::CustomJson(CustomJsonOp {
                        id: PROTOCOL_ID.into(),
                        required_auths: vec!["alice".into()],
                        required_posting_auths: vec![],
                        json: r#"{"op":"token.issue","symbol":"AAA","to":"alice","amount":"500000"}"#.into(),
                    }),
                    HiveOperation::Transfer(L1TransferOp {
                        from: "alice".into(),
                        to: "null".into(),
                        amount_raw: 50_000,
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

        let (st, v) = get_json(&app, "/v1/tokens").await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v["tokens"].as_array().unwrap().len(), 2);

        let (st, v) = get_json(&app, "/v1/balances/alice").await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v["balances"]["AAA"], "400000");

        let (st, v) = get_json(&app, "/v1/quote?from=AAA&to=BBB&amount=10000&fee_to=hive-swap-fees").await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v["quote"]["referrer_fee"], "25");

        let (st, v) = get_json(&app, "/v1/rewards/recipient").await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v["recipient"], "null");
        assert_eq!(v["reserve_fee_hive_raw"], "50000");

        let (st, v) = get_json(&app, "/v1/tx/tx_init").await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v["results"].as_array().unwrap().len(), 7);
    }
}
