mod hive_tx;
mod ledger;
mod strategy;

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use clap::Parser;
use hivedex_engine::state::{IntentRecord, OrderRecord, TokenRecord};
use hivedex_protocol::constants::MIN_INTENT_HIVE_RAW;
use hivedex_protocol::types::{AccountName, Symbol};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::RwLock;
use tower_http::cors::{Any, CorsLayer};
use tracing::{error, info, warn};

use crate::hive_tx::{
    format_hive_l1, format_utc_date, recover_hive_buffer_signer, HiveBroadcaster, HiveOperation,
    HivePrivateKey,
};
use crate::ledger::{LimitBidRecord, MmLedger};
use crate::strategy::{
    limit_bid_unit_price_hive, parse_decimal_to_raw, quote_limit_bids, LimitBidMatch,
    SolverQuoteResponse, VirtualCurve,
};

/// Open-source, self-hosted Rust Market Maker & Personal Limit Buy Engine (`hivedex-mm`).
/// Supports Limit-Only mode (`MM_CURVE_ENABLED=false`), Market-Maker mode (`MM_CURVE_ENABLED=true`),
/// or both simultaneously. Uses ONLY the operator's own Hive wallet — zero custody of user funds.
#[derive(Parser, Debug)]
#[command(name = "hivedex-mm", version, about)]
struct Args {
    /// HiveDEX indexer RPC base URL
    #[arg(long, env = "HIVEDEX_RPC_URL", default_value = "http://127.0.0.1:8080")]
    hivedex_rpc_url: String,

    /// Comma-separated Hive L1 JSON-RPC nodes for broadcasting, auth verification & history checks
    #[arg(
        long,
        env = "HIVE_API_NODES",
        default_value = "https://api.hive.blog,https://api.deathwing.me,https://api.openhive.network"
    )]
    hive_api_nodes: String,

    /// Operator's dedicated Hive account name
    #[arg(long, env = "MM_ACCOUNT")]
    account: String,

    /// Operator's Hive Active private key (WIF). Not required if `--dry-run` is set.
    #[arg(long, env = "MM_ACTIVE_KEY", default_value = "")]
    active_key: String,

    /// Primary target HiveDEX token symbol (e.g. HONEYPOT). Used for curve MM + standing sell orders.
    #[arg(long, env = "MM_TOKEN", default_value = "")]
    token: String,

    /// Optional comma-separated list of allowed token symbols for Limit Buys (defaults to MM_TOKEN; `*` allows any valid HiveDEX token)
    #[arg(long, env = "MM_TOKENS", default_value = "")]
    tokens: String,

    /// Enable automated x*y=k Market Maker curve quoting (set `false` for pure Limit-Buy-Only mode!)
    #[arg(long, env = "MM_CURVE_ENABLED", default_value_t = true)]
    curve_enabled: bool,

    /// Bid/ask spread in basis points for curve mode (25..=2000; default 100 = 1.00%)
    #[arg(long, env = "MM_SPREAD_BPS", default_value_t = 100)]
    spread_bps: u16,

    /// Virtual x*y=k HIVE depth (decimal HIVE, e.g. "100")
    #[arg(long, env = "MM_VIRTUAL_HIVE", default_value = "100")]
    virtual_hive: String,

    /// Virtual x*y=k token depth (whole tokens, e.g. "100000")
    #[arg(long, env = "MM_VIRTUAL_TOKENS", default_value = "100000")]
    virtual_tokens: String,

    /// Optional standing sell order size in whole tokens ("0" disables auto-posting sell orders)
    #[arg(long, env = "MM_ORDER_SELL_TOKENS", default_value = "0")]
    order_sell_tokens: String,

    /// Max HIVE spent per single 1-click intent fill (decimal HIVE, e.g. "50.000")
    #[arg(long, env = "MM_MAX_SINGLE_BUY_HIVE", default_value = "50.000")]
    max_single_buy_hive: String,

    /// Max cumulative HIVE spent per UTC day (decimal HIVE, e.g. "250.000", "0" = unlimited)
    #[arg(long, env = "MM_DAILY_BUY_CAP_HIVE", default_value = "250.000")]
    daily_buy_cap_hive: String,

    /// Poll interval in milliseconds (minimum 1500)
    #[arg(long, env = "MM_POLL_MS", default_value_t = 3000)]
    poll_ms: u64,

    /// Public HTTP RFQ quote & Limit Bid server port
    #[arg(long, env = "MM_PORT", default_value_t = 8090)]
    port: u16,

    /// Bind host address
    #[arg(long, env = "MM_BIND_HOST", default_value = "0.0.0.0")]
    bind_host: String,

    /// Directory for crash-safe redb anti-double-pay ledger & Limit Buy database
    #[arg(long, env = "MM_STATE_DIR", default_value = "/mm-state")]
    state_dir: PathBuf,

    /// Dry-run simulation mode (serves live quotes & logs fills without broadcasting Hive txs)
    #[arg(long, env = "MM_DRY_RUN", default_value_t = false)]
    dry_run: bool,
}

struct CachedAuthKeys {
    keys: Vec<String>,
    fetched_unix: u64,
}

struct SharedState {
    account: String,
    primary_token: Option<String>,
    allowed_tokens: BTreeSet<String>,
    allow_all_tokens: bool,
    curve_enabled: bool,
    dry_run: bool,
    max_single_buy_hive_raw: u128,
    daily_cap_hive_raw: u128,
    order_sell_tokens_str: String,
    curve: RwLock<VirtualCurve>,
    ledger: Arc<MmLedger>,
    rpc_client: Client,
    hivedex_rpc_url: String,
    hive: HiveBroadcaster,
    active_key: Option<HivePrivateKey>,
    initialized_precision: RwLock<bool>,
    default_virtual_hive_raw: u128,
    default_virtual_tokens_str: String,
    auth_key_cache: RwLock<Option<CachedAuthKeys>>,
}

#[derive(Deserialize)]
struct StatusResp {
    synced_block: u64,
    blocks_behind: u64,
}

#[derive(Deserialize)]
struct TokenResp {
    token: TokenRecord,
}

#[derive(Deserialize)]
struct IntentsResp {
    #[serde(default)]
    intents: Vec<IntentRecord>,
}

#[derive(Deserialize)]
struct OrdersResp {
    #[serde(default)]
    orders: Vec<OrderRecord>,
}

#[derive(Deserialize)]
struct BalancesResp {
    #[serde(default)]
    balances: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct QuoteQuery {
    token: Option<String>,
    sell_amount: Option<String>,
}

#[derive(Deserialize)]
struct BidsQuery {
    token: Option<String>,
}

#[derive(Serialize)]
struct PublicBidView {
    bid_id: u64,
    solver: String,
    token: String,
    token_precision: u8,
    total_tokens_raw: String,
    remaining_tokens_raw: String,
    total_hive_raw: String,
    remaining_hive_raw: String,
    price_hive: f64,
    created_at_unix: u64,
    expires_at_unix: u64,
}

impl PublicBidView {
    fn from_record(solver: &str, rec: &LimitBidRecord) -> Self {
        Self {
            bid_id: rec.bid_id,
            solver: solver.to_string(),
            token: rec.token.clone(),
            token_precision: rec.token_precision,
            total_tokens_raw: rec.total_tokens_raw.to_string(),
            remaining_tokens_raw: rec.remaining_tokens_raw.to_string(),
            total_hive_raw: rec.total_hive_raw.to_string(),
            remaining_hive_raw: rec.remaining_hive_raw.to_string(),
            price_hive: limit_bid_unit_price_hive(rec),
            created_at_unix: rec.created_at_unix,
            expires_at_unix: rec.expires_at_unix,
        }
    }
}

#[derive(Deserialize)]
struct CreateBidRequest {
    account: String,
    token: String,
    tokens_raw: String,
    hive_raw: String,
    #[serde(default = "default_bid_ttl_secs")]
    ttl_secs: u64,
    timestamp_ms: u64,
    nonce: String,
    signature: String,
}

fn default_bid_ttl_secs() -> u64 {
    604_800 // 7 days
}

#[derive(Deserialize)]
struct CancelBidRequest {
    account: String,
    bid_id: u64,
    timestamp_ms: u64,
    nonce: String,
    signature: String,
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn now_utc_date() -> String {
    format_utc_date(now_unix_secs())
}

fn is_token_allowed(st: &SharedState, sym: &str) -> bool {
    st.allow_all_tokens || st.allowed_tokens.contains(sym)
}

/// Verify Posting/Active Keychain signature + timestamp window + anti-replay nonce.
async fn verify_operator_signature(
    st: &Arc<SharedState>,
    account: &str,
    timestamp_ms: u64,
    nonce: &str,
    canonical_msg: &str,
    signature_hex: &str,
) -> std::result::Result<(), (StatusCode, String)> {
    let clean_acct = account.trim().to_ascii_lowercase();
    if clean_acct != st.account {
        return Err((
            StatusCode::FORBIDDEN,
            format!("only operator @{} can manage bids on this bot", st.account),
        ));
    }
    if nonce.trim().is_empty() || nonce.len() > 64 {
        return Err((StatusCode::BAD_REQUEST, "invalid nonce".into()));
    }
    let now_secs = now_unix_secs();
    let now_ms = now_secs * 1_000;
    let drift_ms = now_ms.abs_diff(timestamp_ms);
    if drift_ms > 300_000 {
        return Err((
            StatusCode::UNAUTHORIZED,
            "signed request expired (clock drift > 5 minutes)".into(),
        ));
    }

    let recovered = recover_hive_buffer_signer(canonical_msg, signature_hex)
        .map_err(|e| (StatusCode::UNAUTHORIZED, format!("invalid Hive signature: {e}")))?;

    // Fetch & cache operator's authorized STM pubkeys (posting + active) for 60s
    let authorized_keys = {
        let cached = st.auth_key_cache.read().await;
        if let Some(c) = cached.as_ref() {
            if now_secs.saturating_sub(c.fetched_unix) < 60 {
                Some(c.keys.clone())
            } else {
                None
            }
        } else {
            None
        }
    };
    let keys = match authorized_keys {
        Some(k) => k,
        None => {
            let fresh = st
                .hive
                .get_account_authorized_pubkeys(&st.account)
                .await
                .map_err(|e| {
                    (
                        StatusCode::BAD_GATEWAY,
                        format!("failed to verify on-chain Hive keys: {e}"),
                    )
                })?;
            *st.auth_key_cache.write().await = Some(CachedAuthKeys {
                keys: fresh.clone(),
                fetched_unix: now_secs,
            });
            fresh
        }
    };

    if !keys.iter().any(|k| k == &recovered) {
        return Err((
            StatusCode::UNAUTHORIZED,
            format!("signature key {recovered} is not authorized on @{}", st.account),
        ));
    }

    let fresh_nonce = st
        .ledger
        .check_and_record_nonce(nonce.trim(), now_secs)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("ledger error: {e}")))?;
    if !fresh_nonce {
        return Err((StatusCode::CONFLICT, "replayed request nonce".into()));
    }
    Ok(())
}

enum BestQuote {
    LimitBids(LimitBidMatch),
    Curve(SolverQuoteResponse),
}

impl BestQuote {
    fn response(&self) -> &SolverQuoteResponse {
        match self {
            BestQuote::LimitBids(m) => &m.quote,
            BestQuote::Curve(q) => q,
        }
    }
}

/// Evaluate resting Limit Buy bids and (if enabled) the virtual curve, returning whichever pays the seller MORE HIVE.
async fn compute_best_quote(
    st: &Arc<SharedState>,
    token: &str,
    sell_amount_raw: u128,
) -> Result<Option<BestQuote>> {
    let now = now_unix_secs();
    let open_bids = st.ledger.list_open_limit_bids(Some(token), now)?;
    let bid_match = quote_limit_bids(
        &st.account,
        token,
        sell_amount_raw,
        &open_bids,
        st.max_single_buy_hive_raw,
    );

    let curve_quote = if st.curve_enabled && st.primary_token.as_deref() == Some(token) {
        let curve = st.curve.read().await;
        curve.quote_sell_tokens_for_hive(&st.account, token, sell_amount_raw)
    } else {
        None
    };

    match (bid_match, curve_quote) {
        (Some(bm), Some(cq)) => {
            let b_out: u128 = bm.quote.hive_out_raw.parse().unwrap_or(0);
            let c_out: u128 = cq.hive_out_raw.parse().unwrap_or(0);
            if b_out >= c_out {
                Ok(Some(BestQuote::LimitBids(bm)))
            } else {
                Ok(Some(BestQuote::Curve(cq)))
            }
        }
        (Some(bm), None) => Ok(Some(BestQuote::LimitBids(bm))),
        (None, Some(cq)) => Ok(Some(BestQuote::Curve(cq))),
        (None, None) => Ok(None),
    }
}

async fn health_handler(State(st): State<Arc<SharedState>>) -> Response {
    let curve = st.curve.read().await;
    let mid = if st.curve_enabled { curve.mid_price_hive() } else { 0.0 };
    let spread_f = (curve.spread_bps as f64) / 10_000.0;
    let open_bid_count = st
        .ledger
        .list_open_limit_bids(None, now_unix_secs())
        .map(|v| v.len())
        .unwrap_or(0);
    Json(json!({
        "ok": true,
        "engine": "hivedex-mm-rust",
        "account": st.account,
        "token": st.primary_token,
        "tokens": st.allowed_tokens.iter().collect::<Vec<_>>(),
        "allow_all_tokens": st.allow_all_tokens,
        "curve_enabled": st.curve_enabled,
        "limit_bids_supported": true,
        "open_limit_bids": open_bid_count,
        "spot_price_hive": if st.curve_enabled { Some(format!("{mid:.6}")) } else { None },
        "mid_price_hive": mid,
        "bid_price_hive": mid * (1.0 - spread_f),
        "ask_price_hive": mid * (1.0 + spread_f),
        "spread_bps": curve.spread_bps,
        "max_single_hive": format_hive_l1(st.max_single_buy_hive_raw).trim_end_matches(" HIVE"),
        "dry_run": st.dry_run,
    }))
    .into_response()
}

async fn quote_handler(
    State(st): State<Arc<SharedState>>,
    Query(q): Query<QuoteQuery>,
) -> Response {
    let tok = q.token.unwrap_or_default().trim().to_ascii_uppercase();
    let amt_str = q.sell_amount.unwrap_or_default();
    if tok.is_empty() || !is_token_allowed(&st, &tok) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": format!("Unsupported token {tok}") })),
        )
            .into_response();
    }
    let Ok(sell_amount_raw) = amt_str.trim().parse::<u128>() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "sell_amount must be an unsigned integer raw amount" })),
        )
            .into_response();
    };

    match compute_best_quote(&st, &tok, sell_amount_raw).await {
        Ok(Some(best)) => Json(json!({ "ok": true, "quote": best.response() })).into_response(),
        Ok(None) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "Amount out of solver quote bounds" })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": format!("quote error: {e}") })),
        )
            .into_response(),
    }
}

async fn list_bids_handler(
    State(st): State<Arc<SharedState>>,
    Query(q): Query<BidsQuery>,
) -> Response {
    let tok_filter = q
        .token
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty());
    match st
        .ledger
        .list_open_limit_bids(tok_filter.as_deref(), now_unix_secs())
    {
        Ok(mut bids) => {
            bids.sort_by(|a, b| {
                let pa = limit_bid_unit_price_hive(a);
                let pb = limit_bid_unit_price_hive(b);
                pb.partial_cmp(&pa).unwrap_or(std::cmp::Ordering::Equal)
            });
            let views: Vec<PublicBidView> = bids
                .iter()
                .map(|b| PublicBidView::from_record(&st.account, b))
                .collect();
            Json(json!({ "ok": true, "solver": st.account, "bids": views })).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": format!("failed to read bids: {e}") })),
        )
            .into_response(),
    }
}

async fn create_bid_handler(
    State(st): State<Arc<SharedState>>,
    Json(req): Json<CreateBidRequest>,
) -> Response {
    let Ok(sym) = Symbol::parse(&req.token.trim().to_ascii_uppercase()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "invalid token symbol" })),
        )
            .into_response();
    };
    let tok = sym.as_str().to_string();
    if !is_token_allowed(&st, &tok) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": format!("token {tok} not enabled in MM_TOKENS") })),
        )
            .into_response();
    }
    let Ok(tokens_raw) = req.tokens_raw.trim().parse::<u128>() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "tokens_raw must be unsigned integer" })),
        )
            .into_response();
    };
    let Ok(hive_raw) = req.hive_raw.trim().parse::<u128>() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "hive_raw must be unsigned integer" })),
        )
            .into_response();
    };
    if tokens_raw == 0 || hive_raw < MIN_INTENT_HIVE_RAW {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "bid must be >= 0.100 HIVE and > 0 tokens" })),
        )
            .into_response();
    }
    if st.max_single_buy_hive_raw > 0 && hive_raw > st.max_single_buy_hive_raw {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "error": format!("bid exceeds MM_MAX_SINGLE_BUY_HIVE ({})", format_hive_l1(st.max_single_buy_hive_raw))
            })),
        )
            .into_response();
    }
    let ttl_secs = req.ttl_secs.clamp(300, 30 * 86_400);

    let canonical_msg = format!(
        "hivedex-mm:create_bid:{}:{}:{}:{}:{}:{}:{}",
        req.account.trim().to_ascii_lowercase(),
        tok,
        tokens_raw,
        hive_raw,
        ttl_secs,
        req.timestamp_ms,
        req.nonce.trim()
    );
    if let Err((code, msg)) = verify_operator_signature(
        &st,
        &req.account,
        req.timestamp_ms,
        &req.nonce,
        &canonical_msg,
        &req.signature,
    )
    .await
    {
        return (code, Json(json!({ "ok": false, "error": msg }))).into_response();
    }

    // Fetch exact token precision from HiveDEX indexer
    let tok_resp = match st
        .rpc_client
        .get(format!("{}/v1/tokens/{}", st.hivedex_rpc_url, tok))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => match r.json::<TokenResp>().await {
            Ok(tr) => tr,
            Err(e) => {
                return (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({ "ok": false, "error": format!("failed to parse token metadata: {e}") })),
                )
                    .into_response();
            }
        },
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": format!("token {tok} not found on HiveDEX") })),
            )
                .into_response();
        }
    };

    let now = now_unix_secs();
    match st.ledger.insert_limit_bid(
        tok,
        tok_resp.token.precision,
        tokens_raw,
        hive_raw,
        now,
        now + ttl_secs,
    ) {
        Ok(rec) => {
            info!(
                bid_id = rec.bid_id,
                token = %rec.token,
                tokens_raw = rec.total_tokens_raw,
                hive = %format_hive_l1(rec.total_hive_raw),
                "created signed Limit Buy order"
            );
            Json(json!({ "ok": true, "bid": PublicBidView::from_record(&st.account, &rec) }))
                .into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": format!("failed to save bid: {e}") })),
        )
            .into_response(),
    }
}

async fn cancel_bid_handler(
    State(st): State<Arc<SharedState>>,
    Json(req): Json<CancelBidRequest>,
) -> Response {
    let canonical_msg = format!(
        "hivedex-mm:cancel_bid:{}:{}:{}:{}",
        req.account.trim().to_ascii_lowercase(),
        req.bid_id,
        req.timestamp_ms,
        req.nonce.trim()
    );
    if let Err((code, msg)) = verify_operator_signature(
        &st,
        &req.account,
        req.timestamp_ms,
        &req.nonce,
        &canonical_msg,
        &req.signature,
    )
    .await
    {
        return (code, Json(json!({ "ok": false, "error": msg }))).into_response();
    }

    match st.ledger.delete_limit_bid(req.bid_id) {
        Ok(true) => {
            info!(bid_id = req.bid_id, "cancelled Limit Buy order");
            Json(json!({ "ok": true, "cancelled": req.bid_id })).into_response()
        }
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "bid not found" })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": format!("failed to cancel bid: {e}") })),
        )
            .into_response(),
    }
}

async fn poll_once(st: &Arc<SharedState>) -> Result<()> {
    let status: StatusResp = st
        .rpc_client
        .get(format!("{}/v1/status", st.hivedex_rpc_url))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;

    if status.blocks_behind > 10 {
        warn!(
            blocks_behind = status.blocks_behind,
            "pausing MM fill loop: indexer behind LIB"
        );
        return Ok(());
    }

    // Initialize virtual curve precision once if curve mode is enabled on a primary token
    if st.curve_enabled && !*st.initialized_precision.read().await {
        if let Some(ref primary) = st.primary_token {
            if let Ok(resp) = st
                .rpc_client
                .get(format!("{}/v1/tokens/{}", st.hivedex_rpc_url, primary))
                .send()
                .await
            {
                if resp.status().is_success() {
                    if let Ok(tok_resp) = resp.json::<TokenResp>().await {
                        let prec = tok_resp.token.precision;
                        let default_tok_raw =
                            parse_decimal_to_raw(&st.default_virtual_tokens_str, prec)
                                .map_err(|e| anyhow::anyhow!("invalid MM_VIRTUAL_TOKENS: {e}"))?;
                        let (vh, vt) = st
                            .ledger
                            .load_or_init_reserves(st.default_virtual_hive_raw, default_tok_raw)?;
                        {
                            let mut curve = st.curve.write().await;
                            curve.token_precision = prec;
                            curve.virtual_hive_raw = vh;
                            curve.virtual_tokens_raw = vt;
                        }
                        *st.initialized_precision.write().await = true;
                        info!(
                            token = %primary,
                            precision = prec,
                            virtual_hive_raw = vh,
                            virtual_tokens_raw = vt,
                            "initialized curve precision & reserves"
                        );
                    }
                }
            }
        }
    }

    // 1. Inspect ALL open 1-click sell intents designated to this solver account
    let intents_url = format!(
        "{}/v1/intents?solver={}&status=open&limit=50",
        st.hivedex_rpc_url, st.account
    );
    let intents_resp: IntentsResp = st
        .rpc_client
        .get(&intents_url)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;

    let today = now_utc_date();

    for intent in intents_resp.intents {
        if !is_token_allowed(st, &intent.token) {
            continue;
        }
        if st.ledger.is_intent_paid(intent.intent_id)? {
            continue;
        }
        if intent.expiry_block <= status.synced_block.saturating_add(2) {
            continue;
        }

        let Some(best) = compute_best_quote(st, &intent.token, intent.sell_amount).await? else {
            warn!(
                intent_id = intent.intent_id,
                token = %intent.token,
                "skipping intent: no open Limit Bid or curve quote covers sell_amount"
            );
            continue;
        };
        let quoted_hive_raw: u128 = best.response().hive_out_raw.parse().unwrap_or(0);
        if quoted_hive_raw < intent.min_hive {
            warn!(
                intent_id = intent.intent_id,
                min_hive = intent.min_hive,
                live_bid = quoted_hive_raw,
                "skipping intent: min_hive exceeds live bid"
            );
            continue;
        }

        let spent_today = st.ledger.daily_spent_hive(&today)?;
        if st.daily_cap_hive_raw > 0
            && spent_today.saturating_add(intent.min_hive) > st.daily_cap_hive_raw
        {
            warn!(
                intent_id = intent.intent_id,
                daily_cap = %format_hive_l1(st.daily_cap_hive_raw),
                "daily HIVE cap reached; holding fill"
            );
            continue;
        }

        let memo = format!("hivedex:fill_intent:{}", intent.intent_id);
        if let Some(existing_tx) = st
            .hive
            .find_sent_transfer_by_memo(&st.account, &intent.seller, &memo, 100)
            .await?
        {
            info!(
                intent_id = intent.intent_id,
                tx_id = %existing_tx,
                "intent already paid on Hive L1 history; recording in redb ledger"
            );
            st.ledger
                .mark_intent_paid_existing(intent.intent_id, &existing_tx)?;
            continue;
        }

        if st.dry_run {
            info!(
                intent_id = intent.intent_id,
                seller = %intent.seller,
                token = %intent.token,
                source = %best.response().source,
                amount = %format_hive_l1(intent.min_hive),
                "[DRY-RUN] would fill intent"
            );
            continue;
        }

        let Some(key) = st.active_key.as_ref() else {
            continue;
        };

        info!(
            intent_id = intent.intent_id,
            seller = %intent.seller,
            token = %intent.token,
            source = %best.response().source,
            amount = %format_hive_l1(intent.min_hive),
            "broadcasting native L1 HIVE fill_intent transfer"
        );

        let op = HiveOperation::Transfer {
            from: st.account.clone(),
            to: intent.seller.clone(),
            amount_hive_raw: intent.min_hive,
            memo,
        };
        let tx_id = st.hive.broadcast_ops(&[op], key).await?;

        match best {
            BestQuote::LimitBids(bm) => {
                st.ledger.record_limit_bid_intent_fill(
                    intent.intent_id,
                    &tx_id,
                    &today,
                    intent.min_hive,
                    &bm.consumptions,
                )?;
            }
            BestQuote::Curve(_) => {
                let (new_vh, new_vt) = {
                    let mut curve = st.curve.write().await;
                    curve.apply_buy_fill(intent.sell_amount, intent.min_hive);
                    (curve.virtual_hive_raw, curve.virtual_tokens_raw)
                };
                st.ledger.record_intent_fill(
                    intent.intent_id,
                    &tx_id,
                    &today,
                    intent.min_hive,
                    new_vh,
                    new_vt,
                )?;
            }
        }
        info!(
            intent_id = intent.intent_id,
            tx_id = %tx_id,
            "filled sell intent on Hive L1"
        );
    }

    // 2. Optional standing sell order on the HIVE Order Book (curve MM mode only)
    if st.curve_enabled
        && !st.dry_run
        && st.order_sell_tokens_str.trim() != "0"
        && !st.order_sell_tokens_str.trim().is_empty()
    {
        if let Some(ref primary) = st.primary_token {
            if *st.initialized_precision.read().await {
                let precision = st.curve.read().await.token_precision;
                let desired_raw = parse_decimal_to_raw(&st.order_sell_tokens_str, precision)
                    .map_err(|e| anyhow::anyhow!("invalid MM_ORDER_SELL_TOKENS: {e}"))?;
                if desired_raw > 0 {
                    let orders_resp: OrdersResp = st
                        .rpc_client
                        .get(format!(
                            "{}/v1/orders?token={}&status=open&limit=100",
                            st.hivedex_rpc_url, primary
                        ))
                        .send()
                        .await?
                        .error_for_status()?
                        .json()
                        .await?;

                    let has_my_order = orders_resp.orders.iter().any(|o| o.seller == st.account);
                    if !has_my_order {
                        let bal_resp: BalancesResp = st
                            .rpc_client
                            .get(format!("{}/v1/balances/{}", st.hivedex_rpc_url, st.account))
                            .send()
                            .await?
                            .error_for_status()?
                            .json()
                            .await?;
                        let liquid_raw: u128 = bal_resp
                            .balances
                            .get(primary)
                            .and_then(|s| s.parse().ok())
                            .unwrap_or(0);

                        if liquid_raw >= desired_raw {
                            let want_hive_raw = {
                                let curve = st.curve.read().await;
                                curve.ask_hive_for_sell_order(desired_raw)
                            };
                            if let (Some(want_hive), Some(key)) =
                                (want_hive_raw, st.active_key.as_ref())
                            {
                                let payload = json!({
                                    "op": "order.create",
                                    "token": primary,
                                    "sell_amount": desired_raw.to_string(),
                                    "want_hive": want_hive.to_string(),
                                    "expiry_block": status.synced_block + 28_800,
                                });
                                let op = HiveOperation::CustomJson {
                                    required_auths: vec![st.account.clone()],
                                    required_posting_auths: vec![],
                                    id: hivedex_protocol::constants::PROTOCOL_ID.to_string(),
                                    json: payload.to_string(),
                                };
                                let tx_id = st.hive.broadcast_ops(&[op], key).await?;
                                info!(
                                    token = %primary,
                                    sell_amount_raw = desired_raw,
                                    want_hive = %format_hive_l1(want_hive),
                                    tx_id = %tx_id,
                                    "posted standing sell order on HiveDEX Order Book"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "hivedex_mm=info".into()),
        )
        .init();

    let args = Args::parse();

    let account = AccountName::parse(&args.account.trim().to_ascii_lowercase())
        .map_err(|e| anyhow::anyhow!("invalid MM_ACCOUNT: {e}"))?
        .as_str()
        .to_string();

    let primary_token = if args.token.trim().is_empty() {
        None
    } else {
        Some(
            Symbol::parse(&args.token.trim().to_ascii_uppercase())
                .map_err(|e| anyhow::anyhow!("invalid MM_TOKEN: {e}"))?
                .as_str()
                .to_string(),
        )
    };

    let mut allowed_tokens = BTreeSet::new();
    let mut allow_all_tokens = false;
    if let Some(ref p) = primary_token {
        allowed_tokens.insert(p.clone());
    }
    for raw_tok in args.tokens.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()) {
        if raw_tok == "*" {
            allow_all_tokens = true;
        } else {
            let sym = Symbol::parse(&raw_tok.to_ascii_uppercase())
                .map_err(|e| anyhow::anyhow!("invalid symbol in MM_TOKENS ({raw_tok}): {e}"))?;
            allowed_tokens.insert(sym.as_str().to_string());
        }
    }
    if !allow_all_tokens && allowed_tokens.is_empty() {
        if !args.curve_enabled {
            // Limit-Only mode with no MM_TOKEN/MM_TOKENS defaults to allowing any HiveDEX token
            allow_all_tokens = true;
        } else {
            bail!("MM_TOKEN (or MM_TOKENS) is required when MM_CURVE_ENABLED=true");
        }
    }

    let spread_bps = args.spread_bps.clamp(25, 2000);

    let active_key = if args.dry_run {
        None
    } else {
        if args.active_key.trim().is_empty() {
            bail!("MM_ACTIVE_KEY is required unless MM_DRY_RUN=true");
        }
        Some(HivePrivateKey::from_wif(&args.active_key).context("invalid MM_ACTIVE_KEY")?)
    };

    let virtual_hive_raw = parse_decimal_to_raw(&args.virtual_hive, 3)
        .map_err(|e| anyhow::anyhow!("invalid MM_VIRTUAL_HIVE: {e}"))?;
    let max_single_raw = parse_decimal_to_raw(&args.max_single_buy_hive, 3)
        .map_err(|e| anyhow::anyhow!("invalid MM_MAX_SINGLE_BUY_HIVE: {e}"))?;
    let daily_cap_raw = parse_decimal_to_raw(&args.daily_buy_cap_hive, 3)
        .map_err(|e| anyhow::anyhow!("invalid MM_DAILY_BUY_CAP_HIVE: {e}"))?;
    let init_tokens_raw = parse_decimal_to_raw(&args.virtual_tokens, 3).unwrap_or(100_000_000);

    let nodes: Vec<String> = args
        .hive_api_nodes
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let hive = HiveBroadcaster::new(nodes)?;
    let ledger = Arc::new(MmLedger::open(&args.state_dir)?);

    let rpc_client = Client::builder()
        .timeout(Duration::from_secs(8))
        .user_agent("hivedex-mm/0.1")
        .build()?;

    let shared = Arc::new(SharedState {
        account: account.clone(),
        primary_token: primary_token.clone(),
        allowed_tokens,
        allow_all_tokens,
        curve_enabled: args.curve_enabled,
        dry_run: args.dry_run,
        max_single_buy_hive_raw: max_single_raw,
        daily_cap_hive_raw: daily_cap_raw,
        order_sell_tokens_str: args.order_sell_tokens,
        curve: RwLock::new(VirtualCurve {
            virtual_hive_raw,
            virtual_tokens_raw: init_tokens_raw,
            spread_bps,
            max_single_buy_hive_raw: max_single_raw,
            token_precision: 3,
        }),
        ledger,
        rpc_client,
        hivedex_rpc_url: args.hivedex_rpc_url.trim_end_matches('/').to_string(),
        hive,
        active_key,
        initialized_precision: RwLock::new(false),
        default_virtual_hive_raw: virtual_hive_raw,
        default_virtual_tokens_str: args.virtual_tokens,
        auth_key_cache: RwLock::new(None),
    });

    // Background polling loop
    let poll_state = Arc::clone(&shared);
    let poll_ms = args.poll_ms.max(1500);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(poll_ms));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            if let Err(err) = poll_once(&poll_state).await {
                error!(error = %err, "MM poll tick error");
            }
        }
    });

    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any);

    let app = Router::new()
        .route("/", get(health_handler))
        .route("/health", get(health_handler))
        .route("/quote", get(quote_handler))
        .route("/bids", get(list_bids_handler).post(create_bid_handler))
        .route("/bids/cancel", post(cancel_bid_handler))
        .layer(cors)
        .with_state(shared);

    let addr: SocketAddr = format!("{}:{}", args.bind_host, args.port)
        .parse()
        .context("invalid bind address")?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    info!(
        addr = %addr,
        account = %account,
        primary_token = ?primary_token,
        curve_enabled = args.curve_enabled,
        allow_all_tokens = allow_all_tokens,
        dry_run = args.dry_run,
        "hivedex-mm (Rust) listening"
    );

    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
            info!("shutting down hivedex-mm");
        })
        .await?;

    Ok(())
}
