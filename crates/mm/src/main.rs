mod hive_tx;
mod ledger;
mod strategy;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use clap::Parser;
use hivedex_engine::state::{IntentRecord, OrderRecord, TokenRecord};
use hivedex_protocol::types::{AccountName, Symbol};
use reqwest::Client;
use serde::Deserialize;
use serde_json::json;
use tokio::sync::RwLock;
use tower_http::cors::{Any, CorsLayer};
use tracing::{error, info, warn};

use crate::hive_tx::{format_hive_l1, format_utc_date, HiveBroadcaster, HiveOperation, HivePrivateKey};
use crate::ledger::MmLedger;
use crate::strategy::{parse_decimal_to_raw, VirtualCurve};

/// Open-source, self-hosted Rust Market Maker & 1-Click Intent Solver (`hivedex-mm`).
/// Uses ONLY the operator's own Hive wallet & HIVE float — zero custody of user funds.
#[derive(Parser, Debug)]
#[command(name = "hivedex-mm", version, about)]
struct Args {
    /// HiveDEX indexer RPC base URL
    #[arg(long, env = "HIVEDEX_RPC_URL", default_value = "http://127.0.0.1:8080")]
    hivedex_rpc_url: String,

    /// Comma-separated Hive L1 JSON-RPC nodes for broadcasting & history checks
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

    /// Target HiveDEX token symbol (e.g. HONEYPOT)
    #[arg(long, env = "MM_TOKEN")]
    token: String,

    /// Bid/ask spread in basis points (25..=2000; default 100 = 1.00%)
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

    /// Public HTTP RFQ quote server port
    #[arg(long, env = "MM_PORT", default_value_t = 8090)]
    port: u16,

    /// Bind host address
    #[arg(long, env = "MM_BIND_HOST", default_value = "0.0.0.0")]
    bind_host: String,

    /// Directory for crash-safe redb anti-double-pay ledger
    #[arg(long, env = "MM_STATE_DIR", default_value = "/mm-state")]
    state_dir: PathBuf,

    /// Dry-run simulation mode (serves live quotes & logs fills without broadcasting Hive txs)
    #[arg(long, env = "MM_DRY_RUN", default_value_t = false)]
    dry_run: bool,
}

struct SharedState {
    account: String,
    token: String,
    dry_run: bool,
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

fn now_utc_date() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    format_utc_date(secs)
}

async fn health_handler(State(st): State<Arc<SharedState>>) -> Response {
    let curve = st.curve.read().await;
    let mid = curve.mid_price_hive();
    let spread_f = (curve.spread_bps as f64) / 10_000.0;
    Json(json!({
        "ok": true,
        "engine": "hivedex-mm-rust",
        "account": st.account,
        "token": st.token,
        "spot_price_hive": format!("{mid:.6}"),
        "mid_price_hive": mid,
        "bid_price_hive": mid * (1.0 - spread_f),
        "ask_price_hive": mid * (1.0 + spread_f),
        "spread_bps": curve.spread_bps,
        "max_single_hive": format_hive_l1(curve.max_single_buy_hive_raw).trim_end_matches(" HIVE"),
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
    if tok != st.token {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": format!("Unsupported token (serves {})", st.token) })),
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

    let curve = st.curve.read().await;
    match curve.quote_sell_tokens_for_hive(&st.account, &st.token, sell_amount_raw) {
        Some(quote) => Json(json!({ "ok": true, "quote": quote })).into_response(),
        None => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "Amount out of solver quote bounds" })),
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

    // Fetch token metadata once to lock exact on-chain precision & initialize persisted curve reserves
    if !*st.initialized_precision.read().await {
        let tok_resp: TokenResp = st
            .rpc_client
            .get(format!("{}/v1/tokens/{}", st.hivedex_rpc_url, st.token))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;

        let prec = tok_resp.token.precision;
        let default_tok_raw = parse_decimal_to_raw(&st.default_virtual_tokens_str, prec)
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
            token = %st.token,
            precision = prec,
            virtual_hive_raw = vh,
            virtual_tokens_raw = vt,
            "initialized token precision & virtual curve reserves"
        );
    }

    // 1. Inspect open 1-click sell intents designated specifically to this solver account
    let intents_url = format!(
        "{}/v1/intents?solver={}&token={}&status=open&limit=50",
        st.hivedex_rpc_url, st.account, st.token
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
        if st.ledger.is_intent_paid(intent.intent_id)? {
            continue;
        }
        if intent.expiry_block <= status.synced_block.saturating_add(2) {
            continue; // too close to expiry to safely confirm on Hive L1
        }

        let live_quote = {
            let curve = st.curve.read().await;
            curve.quote_sell_tokens_for_hive(&st.account, &st.token, intent.sell_amount)
        };
        let Some(q) = live_quote else {
            warn!(
                intent_id = intent.intent_id,
                "skipping intent: sell_amount outside quote bounds"
            );
            continue;
        };
        let quoted_hive_raw: u128 = q.hive_out_raw.parse().unwrap_or(0);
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
        if st.daily_cap_hive_raw > 0 && spent_today.saturating_add(intent.min_hive) > st.daily_cap_hive_raw {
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
        info!(
            intent_id = intent.intent_id,
            tx_id = %tx_id,
            "filled sell intent on Hive L1"
        );
    }

    // 2. Optional standing sell order on the HIVE Order Book (two-way liquidity)
    if !st.dry_run && st.order_sell_tokens_str.trim() != "0" && !st.order_sell_tokens_str.trim().is_empty() {
        let precision = st.curve.read().await.token_precision;
        let desired_raw = parse_decimal_to_raw(&st.order_sell_tokens_str, precision)
            .map_err(|e| anyhow::anyhow!("invalid MM_ORDER_SELL_TOKENS: {e}"))?;
        if desired_raw > 0 {
            let orders_resp: OrdersResp = st
                .rpc_client
                .get(format!(
                    "{}/v1/orders?token={}&status=open&limit=100",
                    st.hivedex_rpc_url, st.token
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
                    .get(&st.token)
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);

                if liquid_raw >= desired_raw {
                    let want_hive_raw = {
                        let curve = st.curve.read().await;
                        curve.ask_hive_for_sell_order(desired_raw)
                    };
                    if let (Some(want_hive), Some(key)) = (want_hive_raw, st.active_key.as_ref()) {
                        let payload = json!({
                            "op": "order.create",
                            "token": st.token,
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
                            token = %st.token,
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
    let token = Symbol::parse(&args.token.trim().to_ascii_uppercase())
        .map_err(|e| anyhow::anyhow!("invalid MM_TOKEN: {e}"))?
        .as_str()
        .to_string();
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
    // Temporary initial tokens assuming precision 3 until first /v1/tokens/{symbol} sync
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
        token: token.clone(),
        dry_run: args.dry_run,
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
        .layer(cors)
        .with_state(shared);

    let addr: SocketAddr = format!("{}:{}", args.bind_host, args.port)
        .parse()
        .context("invalid bind address")?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    info!(
        addr = %addr,
        account = %account,
        token = %token,
        spread_bps = spread_bps,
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
