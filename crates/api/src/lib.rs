use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use hivedex_engine::{CandleInterval, Engine, EngineError, IntentStatus, OrderStatus};
use hivedex_protocol::{CLAIM_FEE_ACCOUNT, SYMBOL_RESERVE_HIVE_RAW, TOKEN_CREATE_FEE_ACCOUNT};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::broadcast;
use tower::limit::ConcurrencyLimitLayer;
use tower_http::cors::CorsLayer;
use tower_http::timeout::TimeoutLayer;
use tower_http::trace::TraceLayer;
use tracing::{debug, error};

/// Maximum simultaneous public WebSocket subscribers per node (DoS guard).
const MAX_WS_CLIENTS: usize = 512;

/// Real-time push event broadcast over `/v1/ws` whenever a Hive block is indexed.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WsEvent {
    Hello {
        protocol_id: String,
        version: String,
        synced_block: u64,
        chain_lib: u64,
        blocks_behind: u64,
        state_root: String,
        op_count: u64,
        ws_clients: usize,
    },
    Block {
        synced_block: u64,
        chain_lib: u64,
        blocks_behind: u64,
        state_root: String,
        ops_applied: u64,
        tx_ids: Vec<String>,
        event_kinds: Vec<String>,
        accounts: Vec<String>,
    },
}

#[derive(Clone)]
pub struct AppState {
    pub engine: Arc<Engine>,
    pub chain_lib: Arc<AtomicU64>,
    pub ws_tx: broadcast::Sender<WsEvent>,
    pub ws_clients: Arc<AtomicUsize>,
}

impl AppState {
    pub fn new(
        engine: Arc<Engine>,
        chain_lib: Arc<AtomicU64>,
        ws_tx: broadcast::Sender<WsEvent>,
    ) -> Self {
        Self {
            engine,
            chain_lib,
            ws_tx,
            ws_clients: Arc::new(AtomicUsize::new(0)),
        }
    }
}

pub fn build_router(state: AppState) -> Router {
    let rest = Router::new()
        .route("/", get(health))
        .route("/health", get(health))
        .route("/v1/status", get(status))
        .route("/v1/state-root/{block}", get(get_state_root_at))
        .route("/v1/tokens", get(list_tokens))
        .route("/v1/tokens/{symbol}", get(get_token))
        .route("/v1/hp-launches/{symbol}/delegators", get(list_hp_launch_delegators))
        .route("/v1/hp-launches/{symbol}/account/{account}", get(get_hp_launch_account))
        .route("/v1/stakers/{symbol}", get(list_stakers))
        .route("/v1/balances/{account}", get(get_balances))
        .route("/v1/markets", get(list_markets))
        .route("/v1/markets/{symbol}/candles", get(list_market_candles))
        .route("/v1/orders", get(list_orders))
        .route("/v1/intents", get(list_intents))
        .route("/v1/nodes", get(list_nodes))
        .route("/v1/solvers", get(list_solvers))
        .route("/v1/events", get(list_events))
        .route("/v1/txs", get(list_txs))
        .route("/v1/tx/{tx_id}", get(get_tx))
        .layer(ConcurrencyLimitLayer::new(64))
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            Duration::from_secs(5),
        ));

    // WebSocket endpoint sits outside the 5s HTTP TimeoutLayer & 64-req ConcurrencyLimitLayer,
    // guarded by its own MAX_WS_CLIENTS atomic cap.
    Router::new()
        .route("/v1/ws", get(ws_upgrade))
        .merge(rest)
        .layer(CorsLayer::permissive())
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

async fn ws_upgrade(ws: WebSocketUpgrade, State(st): State<AppState>) -> Response {
    // Atomically reserve a WebSocket subscriber slot via CAS loop (eliminates load/fetch_add TOCTOU).
    let active_now = loop {
        let cur = st.ws_clients.load(Ordering::Acquire);
        if cur >= MAX_WS_CLIENTS {
            return api_err(
                StatusCode::SERVICE_UNAVAILABLE,
                "WS_CAPACITY",
                "websocket subscriber limit reached",
            );
        }
        if st
            .ws_clients
            .compare_exchange_weak(cur, cur + 1, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            break cur + 1;
        }
    };
    let guard = WsClientGuard(Arc::clone(&st.ws_clients));
    ws.max_message_size(4096)
        .on_upgrade(move |socket| handle_ws(socket, st, guard, active_now))
}

struct WsClientGuard(Arc<AtomicUsize>);
impl Drop for WsClientGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

async fn ws_send_bounded(socket: &mut WebSocket, msg: Message) -> bool {
    tokio::time::timeout(Duration::from_secs(5), socket.send(msg))
        .await
        .map(|r| r.is_ok())
        .unwrap_or(false)
}

async fn handle_ws(mut socket: WebSocket, st: AppState, _guard: WsClientGuard, active_now: usize) {
    debug!(ws_clients = active_now, "websocket client connected");

    // Send immediate hello snapshot so the client has synced state on connect
    if let Ok(Ok(s)) =
        tokio::task::spawn_blocking({
            let eng = Arc::clone(&st.engine);
            move || eng.status()
        })
        .await
    {
        let lib = st.chain_lib.load(Ordering::Relaxed);
        let hello = WsEvent::Hello {
            protocol_id: s.protocol_id,
            version: s.version,
            synced_block: s.synced_block,
            chain_lib: lib,
            blocks_behind: lib.saturating_sub(s.synced_block),
            state_root: s.state_root,
            op_count: s.op_count,
            ws_clients: active_now,
        };
        if let Ok(txt) = serde_json::to_string(&hello) {
            if !ws_send_bounded(&mut socket, Message::Text(txt.into())).await {
                return;
            }
        }
    }

    let mut rx = st.ws_tx.subscribe();
    let mut ping_iv = tokio::time::interval(Duration::from_secs(25));
    ping_iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ping_iv.tick().await;
    let mut missed_pongs: u8 = 0;

    loop {
        tokio::select! {
            ev = rx.recv() => {
                match ev {
                    Ok(event) => {
                        if let Ok(txt) = serde_json::to_string(&event) {
                            if !ws_send_bounded(&mut socket, Message::Text(txt.into())).await {
                                break;
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        continue;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            _ = ping_iv.tick() => {
                if missed_pongs >= 2 {
                    break;
                }
                missed_pongs += 1;
                if !ws_send_bounded(&mut socket, Message::Ping(Vec::new().into())).await {
                    break;
                }
            }
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Pong(_))) => {
                        missed_pongs = 0;
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        missed_pongs = 0;
                        if !ws_send_bounded(&mut socket, Message::Pong(payload)).await {
                            break;
                        }
                    }
                    Some(Ok(Message::Text(txt))) if txt.trim().eq_ignore_ascii_case("ping") => {
                        missed_pongs = 0;
                        if !ws_send_bounded(&mut socket, Message::Text("{\"type\":\"pong\"}".into())).await {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Err(_)) => break,
                    _ => {}
                }
            }
        }
    }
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
                "claim_fee_account": CLAIM_FEE_ACCOUNT,
                "ws_supported": true,
                "ws_clients": st.ws_clients.load(Ordering::Relaxed),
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
    match run_engine("get_token", Arc::clone(&st.engine), move |e| e.get_token(&sym)).await {
        Ok(Some(token)) => Json(json!({ "ok": true, "token": token })).into_response(),
        Ok(None) => api_err(StatusCode::NOT_FOUND, "NOT_FOUND", "token not found"),
        Err(resp) => resp,
    }
}

async fn list_hp_launch_delegators(
    State(st): State<AppState>,
    Path(symbol): Path<String>,
    Query(q): Query<PageQuery>,
) -> Response {
    let sym = symbol.to_ascii_uppercase();
    let sym_resp = sym.clone();
    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    match run_engine("list_hp_launch_delegators", Arc::clone(&st.engine), move |e| {
        e.list_hp_launch_delegators(&sym, limit)
    })
    .await
    {
        Ok(delegators) => Json(json!({ "ok": true, "symbol": sym_resp, "delegators": delegators })).into_response(),
        Err(resp) => resp,
    }
}

async fn get_hp_launch_account(
    State(st): State<AppState>,
    Path((symbol, account)): Path<(String, String)>,
) -> Response {
    let sym = symbol.to_ascii_uppercase();
    let acct = account.to_ascii_lowercase();
    match run_engine("get_hp_launch_account", Arc::clone(&st.engine), move |e| {
        e.get_hp_launch_account(&sym, &acct)
    })
    .await
    {
        Ok(Some(view)) => Json(json!({ "ok": true, "launch_account": view })).into_response(),
        Ok(None) => api_err(StatusCode::NOT_FOUND, "NOT_FOUND", "HP launch not found for token"),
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
        let claimable_stake_rewards = e.list_account_claimable_stake_rewards(&acct_clone)?;
        Ok((
            balances,
            staked,
            delegated_out,
            delegated_in,
            pending_unstake,
            pending_unstakes,
            claimable_stake_rewards,
        ))
    })
    .await
    {
        Ok((balances_raw, staked_raw, del_out_raw, del_in_raw, pu_raw, pending_unstakes, rewards_raw)) => {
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
                "claimable_stake_rewards": to_str_map(rewards_raw),
            }))
            .into_response()
        }
        Err(resp) => resp,
    }
}

async fn list_markets(State(st): State<AppState>) -> Response {
    match run_engine("list_markets", Arc::clone(&st.engine), |e| e.list_markets()).await {
        Ok(markets) => Json(json!({ "ok": true, "markets": markets })).into_response(),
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

async fn list_market_candles(
    State(st): State<AppState>,
    Path(symbol): Path<String>,
    Query(q): Query<CandlesQuery>,
) -> Response {
    let sym = symbol.to_ascii_uppercase();
    let sym_resp = sym.clone();
    let iv_str = q.interval.as_deref().unwrap_or("1h");
    let Some(interval) = CandleInterval::parse_str(iv_str) else {
        return api_err(
            StatusCode::BAD_REQUEST,
            "INVALID_INTERVAL",
            "interval must be one of: 5m, 15m, 1h, 4h, 1d",
        );
    };
    let limit = q.limit.unwrap_or(200).clamp(1, 500);
    match run_engine("list_market_candles", Arc::clone(&st.engine), move |e| {
        e.list_market_candles(&sym, interval, limit)
    })
    .await
    {
        Ok(candles) => Json(json!({
            "ok": true,
            "symbol": sym_resp,
            "interval": interval.as_str(),
            "candles": candles,
        }))
        .into_response(),
        Err(resp) => resp,
    }
}

#[derive(Deserialize)]
struct OrdersQuery {
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

async fn list_orders(State(st): State<AppState>, Query(q): Query<OrdersQuery>) -> Response {
    let tok = q.token.map(|s| s.to_ascii_uppercase());
    let status = match q.status.as_deref() {
        None | Some("open") => Some(OrderStatus::Open),
        Some("all") => None,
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
        let orders = e.list_orders(tok.as_deref(), status, limit)?;
        let active_claims = e.list_active_claims(tok.as_deref(), limit)?;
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

#[derive(Deserialize)]
struct IntentsQuery {
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    seller: Option<String>,
    #[serde(default)]
    solver: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

async fn list_intents(State(st): State<AppState>, Query(q): Query<IntentsQuery>) -> Response {
    let tok = q.token.map(|s| s.to_ascii_uppercase());
    let seller = q.seller.map(|s| s.to_ascii_lowercase());
    let solver = q.solver.map(|s| s.to_ascii_lowercase());
    let status = match q.status.as_deref() {
        None | Some("open") => Some(IntentStatus::Open),
        Some("all") => None,
        Some("filled") => Some(IntentStatus::Filled),
        Some("cancelled") => Some(IntentStatus::Cancelled),
        Some("expired") => Some(IntentStatus::Expired),
        Some(_) => {
            return api_err(
                StatusCode::BAD_REQUEST,
                "INVALID_STATUS",
                "status must be open, filled, cancelled, expired, or all",
            )
        }
    };
    let limit = q.limit.unwrap_or(100).clamp(1, 200);
    match run_engine("list_intents", Arc::clone(&st.engine), move |e| {
        e.list_intents(
            tok.as_deref(),
            seller.as_deref(),
            solver.as_deref(),
            status,
            limit,
        )
    })
    .await
    {
        Ok(intents) => Json(json!({ "ok": true, "intents": intents })).into_response(),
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
struct SolversQuery {
    #[serde(default)]
    token: Option<String>,
}

async fn list_solvers(State(st): State<AppState>, Query(q): Query<SolversQuery>) -> Response {
    let tok = q.token.map(|s| s.to_ascii_uppercase());
    match run_engine("list_solvers", Arc::clone(&st.engine), move |e| {
        e.list_solvers(tok.as_deref())
    })
    .await
    {
        Ok(solvers) => Json(json!({ "ok": true, "solvers": solvers })).into_response(),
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
    async fn api_serves_markets_orders_intents_solvers_nodes_and_candles() {
        let dir = tempdir().unwrap();
        let engine = Arc::new(Engine::open(dir.path().join("api.redb"), 100).unwrap());

        engine
            .apply_block(&HiveBlock {
                block_num: 100,
                block_id: format!("{:040x}", 100u64),
                previous: format!("{:040x}", 99u64),
                timestamp: "2026-12-15T06:00:00".into(),
                witness: "w1".into(),
                transactions: vec![HiveTransaction {
                    tx_id: "tx_init".into(),
                    operations: vec![
                        HiveOperation::Transfer(L1TransferOp {
                            from: "alice".into(),
                            to: TOKEN_CREATE_FEE_ACCOUNT.into(),
                            amount_raw: SYMBOL_RESERVE_HIVE_RAW,
                            asset: L1Asset::Hive,
                            memo: "hivedex:reserve:HONEYPOT".into(),
                        }),
                        HiveOperation::CustomJson(CustomJsonOp {
                            id: PROTOCOL_ID.into(),
                            required_auths: vec!["alice".into()],
                            required_posting_auths: vec![],
                            json: r#"{"op":"token.create","symbol":"HONEYPOT","precision":3,"max_supply":"10000000","initial_supply":"5000000","mintable":true,"unstake_cooldown_blocks":1200}"#.into(),
                        }),
                        HiveOperation::CustomJson(CustomJsonOp {
                            id: PROTOCOL_ID.into(),
                            required_auths: vec!["alice".into()],
                            required_posting_auths: vec![],
                            json: r#"{"op":"order.create","token":"HONEYPOT","sell_amount":"1000000","want_hive":"10000","expiry_block":500}"#.into(),
                        }),
                        HiveOperation::CustomJson(CustomJsonOp {
                            id: PROTOCOL_ID.into(),
                            required_auths: vec!["alice".into()],
                            required_posting_auths: vec![],
                            json: r#"{"op":"intent.sell","token":"HONEYPOT","sell_amount":"500000","min_hive":"4500","solver":"mmbot","expiry_block":120,"fee_to":"hive-swap-fees"}"#.into(),
                        }),
                        HiveOperation::CustomJson(CustomJsonOp {
                            id: PROTOCOL_ID.into(),
                            required_auths: vec![],
                            required_posting_auths: vec!["mmbot".into()],
                            json: r#"{"op":"solver.announce","url":"https://mm.example.com","tokens":["HONEYPOT"],"label":"Official MM","spread_bps":100}"#.into(),
                        }),
                    ],
                }],
            })
            .unwrap();

        engine
            .apply_block(&HiveBlock {
                block_num: 101,
                block_id: format!("{:040x}", 101u64),
                previous: format!("{:040x}", 100u64),
                timestamp: "2026-12-15T06:00:03".into(),
                witness: "w1".into(),
                transactions: vec![HiveTransaction {
                    tx_id: "tx_fill".into(),
                    operations: vec![HiveOperation::Transfer(L1TransferOp {
                        from: "mmbot".into(),
                        to: "alice".into(),
                        amount_raw: 4_800,
                        asset: L1Asset::Hive,
                        memo: "hivedex:fill_intent:1".into(),
                    })],
                }],
            })
            .unwrap();

        let (ws_tx, _) = broadcast::channel(32);
        let app = build_router(AppState::new(
            engine,
            Arc::new(AtomicU64::new(101)),
            ws_tx,
        ));

        let (st, v) = get_json(&app, "/v1/markets").await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v["markets"][0]["symbol"], "HONEYPOT");
        assert_eq!(v["markets"][0]["total_trades"], 1);
        assert_eq!(v["markets"][0]["total_volume_hive"], "4800");

        let (st, v) = get_json(&app, "/v1/markets/HONEYPOT/candles?interval=1h").await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v["candles"].as_array().unwrap().len(), 1);

        let (st, v) = get_json(&app, "/v1/solvers?token=HONEYPOT").await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v["solvers"][0]["account"], "mmbot");

        let (st, v) = get_json(&app, "/v1/intents?status=all").await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v["intents"][0]["status"], "filled");

        let (st, v) = get_json(&app, "/v1/txs?limit=10").await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v["txs"].as_array().unwrap().len(), 2);
    }
}
