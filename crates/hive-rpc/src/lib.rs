//! Resilient multi-node Hive L1 JSON-RPC client supporting both `block_api` (HF26/NAI)
//! and `condenser_api` encodings, with strict block integrity and response-size checks.
//!
//! Every block batch must be returned *identically* (after decoding) by at least `quorum`
//! distinct endpoints before it is handed to the engine, and `get_dynamic_global_properties`
//! requires an agreeing cluster of `quorum` endpoints within `MAX_DGP_SPREAD_BLOCKS` before
//! returning the cluster's minimum LIB. Fewer than `quorum` lying or lagging endpoints cannot
//! inject, alter, or stall sync. Note that `hivedexd` does not verify Hive witness block
//! signatures or transaction merkle proofs — a coalition of `quorum` colluding RPC endpoints
//! (or a single endpoint when `quorum == 1`) is within the operator's trust boundary.

use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use hivedex_protocol::{
    parse_hive_l1_amount, parse_hive_vests_amount, CustomJsonOp, HiveBlock, HiveOperation,
    HiveTransaction, L1Asset, L1DelegateVestsOp, L1LimitOrderCancelOp, L1LimitOrderCreateOp,
    L1TransferOp,
};
use reqwest::Client;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use thiserror::Error;
use tracing::{debug, error, warn};

/// Hard cap on any single Hive JSON-RPC HTTP response body (32 MiB) to prevent OOM DoS.
pub const MAX_RPC_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

/// Maximum blocks requested per `block_api.get_block_range` call.
pub const MAX_BLOCK_BATCH: u32 = 200;

/// Maximum LIB spread (blocks, ~10 min) allowed between endpoints in an agreeing DGP quorum cluster.
pub const MAX_DGP_SPREAD_BLOCKS: u64 = 200;

/// Default number of distinct endpoints that must agree on every block batch and LIB.
pub const DEFAULT_RPC_QUORUM: usize = 2;

/// Cooldown applied to an endpoint that returns HTTP 429 (rate limited) before retrying it
/// ahead of healthy peers.
const RATE_LIMIT_COOLDOWN_MS: u64 = 45_000;

/// Cooldown applied to an endpoint after a transport/timeout/5xx error before retrying it
/// ahead of healthy peers.
const ENDPOINT_ERROR_COOLDOWN_MS: u64 = 20_000;

/// Default public Hive L1 RPC fallback endpoints (used when `HIVEDEX_HIVE_RPC` is unset and
/// PeakD Beacon discovery is disabled or unreachable, and appended as guaranteed backups after
/// Beacon-verified endpoints).
pub const DEFAULT_HIVE_NODES: &[&str] = &[
    "https://api.syncad.com",
    "https://api.hive.blog",
    "https://rpc.mahdiyari.info",
    "https://techcoderx.com",
    "https://api.deathwing.me",
    "https://hiveapi.actifit.io",
    "https://api.c0ff33a.uk",
    "https://api.openhive.network",
];

/// PeakD Hive Beacon live RPC health endpoint (returns scored public Hive L1 API nodes).
pub const PEAKD_BEACON_NODES_URL: &str = "https://beacon.peakd.com/api/nodes";

/// Maximum accepted Beacon JSON response size (128 KiB).
const MAX_BEACON_RESPONSE_BYTES: usize = 128 * 1024;

/// Minimum PeakD Beacon health score (`0..=100`) required to prioritize a node.
const MIN_BEACON_SCORE: u32 = 90;

/// Maximum number of additional non-default nodes accepted from Beacon.
/// Strictly capped at 1 so untrusted Beacon-only domains can never occupy both `quorum=2` slots.
const MAX_BEACON_EXTRA_NODES: usize = 1;

#[derive(Debug, Error)]
pub enum HiveRpcError {
    #[error("all hive rpc nodes failed: {0}")]
    AllNodesFailed(String),
    /// Every endpoint failed and at least one failure was an oversized or undecodable body.
    /// Callers should retry with a smaller batch.
    #[error("hive rpc response oversized or undecodable: {0}")]
    Payload(String),
    #[error("decode error: {0}")]
    Decode(String),
    #[error("hive rpc quorum not reached: {0}")]
    QuorumNotReached(String),
    #[error("invalid hive rpc configuration: {0}")]
    Config(String),
}

impl HiveRpcError {
    /// True when retrying with a smaller block batch may succeed.
    pub fn should_shrink_batch(&self) -> bool {
        matches!(self, Self::Payload(_))
    }

    /// Short, URL-free description safe to expose on public status endpoints
    /// (configured RPC URLs may embed credentials or API keys).
    pub fn public_summary(&self) -> &'static str {
        match self {
            Self::AllNodesFailed(_) => "all hive rpc endpoints failed",
            Self::Payload(_) => "hive rpc response oversized or undecodable",
            Self::Decode(_) => "hive rpc decode error",
            Self::QuorumNotReached(_) => "hive rpc endpoints disagree or too few responded (quorum not reached)",
            Self::Config(_) => "invalid hive rpc configuration",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DynamicGlobalProperties {
    pub head_block_number: u64,
    pub last_irreversible_block_num: u64,
    pub time: String,
}

/// Reject non-https Hive RPC URLs unless `allow_insecure` is set. Plain `http` to a
/// loopback host (`localhost`, `127.0.0.0/8`, `::1`) is always allowed.
pub fn validate_node_urls(nodes: &[String], allow_insecure: bool) -> Result<(), HiveRpcError> {
    for n in nodes {
        let url = reqwest::Url::parse(n)
            .map_err(|e| HiveRpcError::Config(format!("unparseable Hive RPC URL: {e}")))?;
        let host = url.host_str().unwrap_or("");
        match url.scheme() {
            "https" => {}
            "http" if allow_insecure || is_loopback_host(host) => {}
            "http" => {
                return Err(HiveRpcError::Config(format!(
                    "refusing plain-http Hive RPC host `{host}`: use https, a localhost node, \
                     or pass --allow-insecure-rpc"
                )))
            }
            other => {
                return Err(HiveRpcError::Config(format!(
                    "unsupported Hive RPC URL scheme `{other}` for host `{host}`"
                )))
            }
        }
    }
    Ok(())
}

fn is_loopback_host(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.trim_start_matches('[')
        .trim_end_matches(']')
        .parse::<IpAddr>()
        .map(|ip| ip.is_loopback())
        .unwrap_or(false)
}

fn is_valid_public_https_endpoint(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let url = reqwest::Url::parse(trimmed).ok()?;
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let host = url.host_str()?;
    if host.is_empty() || is_loopback_host(host) || host.eq_ignore_ascii_case("localhost") {
        return None;
    }
    // Reject raw IP literals (private/link-local/loopback/etc.) from external discovery.
    if host.trim_start_matches('[').trim_end_matches(']').parse::<IpAddr>().is_ok() {
        return None;
    }
    Some(trimmed.to_string())
}

#[derive(Deserialize)]
struct BeaconNodeEntry {
    #[serde(default)]
    endpoint: String,
    #[serde(default)]
    score: u32,
    #[serde(default)]
    fail: u32,
}

/// Merge PeakD Beacon health scores with compiled `DEFAULT_HIVE_NODES`:
/// 1. Built-in defaults confirmed healthy (`score >= 90`) by Beacon, ordered by score/reliability.
/// 2. Remaining built-in `DEFAULT_HIVE_NODES` as guaranteed defaults before any untrusted domain.
/// 3. At most 1 additional healthy public HTTPS witness node discovered from Beacon (`MAX_BEACON_EXTRA_NODES = 1`).
///
/// Keeping ALL compiled defaults ahead of Beacon-only endpoints and capping untrusted Beacon-only
/// additions to 1 guarantees a compromised discovery feed can NEVER occupy both `quorum=2` slots
/// while still ranking healthy built-in defaults first and allowing 1 community fallback node.
pub fn merge_beacon_nodes_with_defaults(body: &[u8]) -> Result<Vec<String>, HiveRpcError> {
    let entries: Vec<BeaconNodeEntry> = serde_json::from_slice(body)
        .map_err(|e| HiveRpcError::Decode(format!("invalid beacon json: {e}")))?;
    let mut healthy: Vec<(String, u32, u32)> = Vec::new();
    for entry in entries {
        if entry.score < MIN_BEACON_SCORE {
            continue;
        }
        let Some(clean) = is_valid_public_https_endpoint(&entry.endpoint) else {
            continue;
        };
        if !healthy.iter().any(|(u, _, _)| u.eq_ignore_ascii_case(&clean)) {
            healthy.push((clean, entry.score, entry.fail));
        }
    }
    healthy.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.2.cmp(&b.2)));

    let is_default = |url: &str| {
        DEFAULT_HIVE_NODES
            .iter()
            .any(|d| d.eq_ignore_ascii_case(url))
    };

    let mut out: Vec<String> = Vec::new();
    let push_unique = |list: &mut Vec<String>, url: String| {
        if !list.iter().any(|u| u.eq_ignore_ascii_case(&url)) {
            list.push(url);
        }
    };

    // Tier 1: Built-in defaults confirmed healthy by Beacon (keeps strict-429 openhive after peers of equal score).
    let mut tier1: Vec<&(String, u32, u32)> = healthy.iter().filter(|(u, _, _)| is_default(u)).collect();
    tier1.sort_by_key(|(u, score, fail)| {
        let deprioritize_burst_limited = u.eq_ignore_ascii_case("https://api.openhive.network");
        (std::cmp::Reverse(*score), *fail, deprioritize_burst_limited)
    });
    for (u, _, _) in tier1 {
        push_unique(&mut out, u.clone());
    }

    // Tier 2: Remaining built-in defaults (always ahead of untrusted Beacon-only domains).
    for &d in DEFAULT_HIVE_NODES {
        push_unique(&mut out, d.to_string());
    }

    // Tier 3: At most 1 additional healthy community endpoint discovered via Beacon.
    for (u, _, _) in healthy
        .iter()
        .filter(|(u, _, _)| !is_default(u))
        .take(MAX_BEACON_EXTRA_NODES)
    {
        push_unique(&mut out, u.clone());
    }

    Ok(out)
}

/// Fetch live healthy Hive L1 RPC nodes from PeakD Beacon (`beacon_url`), falling back cleanly
/// to `DEFAULT_HIVE_NODES` on any network/HTTP/parse error.
pub async fn fetch_beacon_nodes_with_fallback(beacon_url: &str) -> Vec<String> {
    let fallback = || DEFAULT_HIVE_NODES.iter().map(|s| (*s).to_string()).collect();
    let Ok(client) = Client::builder()
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("hivedexd/0.5")
        .build()
    else {
        return fallback();
    };
    let mut resp = match client.get(beacon_url).send().await {
        Ok(r) if r.status().is_success() => r,
        Ok(r) => {
            warn!(url = beacon_url, status = %r.status(), "PeakD Beacon returned non-success; using default Hive RPC nodes");
            return fallback();
        }
        Err(e) => {
            warn!(url = beacon_url, error = %e, "PeakD Beacon unreachable; using default Hive RPC nodes");
            return fallback();
        }
    };
    let mut buf = Vec::new();
    while let Ok(Some(chunk)) = resp.chunk().await {
        if buf.len().saturating_add(chunk.len()) > MAX_BEACON_RESPONSE_BYTES {
            warn!(url = beacon_url, "PeakD Beacon response exceeded 128 KiB cap; using default Hive RPC nodes");
            return fallback();
        }
        buf.extend_from_slice(&chunk);
    }
    match merge_beacon_nodes_with_defaults(&buf) {
        Ok(nodes) if !nodes.is_empty() => nodes,
        Ok(_) => fallback(),
        Err(e) => {
            warn!(url = beacon_url, error = %e, "failed parsing PeakD Beacon response; using default Hive RPC nodes");
            fallback()
        }
    }
}

#[derive(Deserialize)]
struct RpcEnvelope<T> {
    result: Option<T>,
    error: Option<Value>,
}

#[derive(Deserialize)]
struct BlockRangeResult {
    blocks: Vec<RawBlock>,
}

/// Minimal typed view of a `block_api` block. Unused fields (signatures, extensions,
/// ref_block_*, ...) are skipped during deserialization instead of being kept in memory.
#[derive(Debug, Deserialize)]
pub struct RawBlock {
    block_id: Option<String>,
    previous: Option<String>,
    timestamp: Option<String>,
    witness: Option<String>,
    transactions: Option<Vec<RawTransaction>>,
    transaction_ids: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
struct RawTransaction {
    #[serde(default)]
    operations: Vec<Value>,
    transaction_id: Option<String>,
}

/// One endpoint's failure: message plus whether it was a size-cap / body-decode or 429 failure.
struct EndpointFailure {
    msg: String,
    payload: bool,
    rate_limited: bool,
}

pub struct HiveRpcClient {
    http: Client,
    nodes: Vec<String>,
    quorum: usize,
    cursor: AtomicUsize,
    started_at: Instant,
    cooldown_until_ms: Vec<AtomicU64>,
}

impl HiveRpcClient {
    /// Client over `nodes` (or the built-in list when empty) with the default quorum,
    /// clamped to the number of distinct endpoints.
    pub fn new(nodes: Vec<String>) -> Self {
        let nodes = Self::normalize_nodes(nodes);
        let quorum = DEFAULT_RPC_QUORUM.min(nodes.len()).max(1);
        Self::build(nodes, quorum)
    }

    /// Client requiring `quorum` distinct endpoints to agree. Errors if `quorum` is 0 or
    /// exceeds the number of distinct endpoints.
    pub fn with_quorum(nodes: Vec<String>, quorum: usize) -> Result<Self, HiveRpcError> {
        let nodes = Self::normalize_nodes(nodes);
        if quorum == 0 || quorum > nodes.len() {
            return Err(HiveRpcError::Config(format!(
                "rpc quorum {quorum} must be between 1 and the number of distinct Hive RPC endpoints ({})",
                nodes.len()
            )));
        }
        Ok(Self::build(nodes, quorum))
    }

    pub fn quorum(&self) -> usize {
        self.quorum
    }

    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    fn normalize_nodes(nodes: Vec<String>) -> Vec<String> {
        let nodes: Vec<String> = if nodes.is_empty() {
            DEFAULT_HIVE_NODES.iter().map(|s| (*s).to_string()).collect()
        } else {
            nodes
        };
        // Distinct endpoints only: a duplicated URL must not count twice toward quorum.
        let mut out: Vec<String> = Vec::with_capacity(nodes.len());
        for n in nodes {
            let n = n.trim().trim_end_matches('/').to_string();
            if !n.is_empty() && !out.iter().any(|o| o.eq_ignore_ascii_case(&n)) {
                out.push(n);
            }
        }
        out
    }

    fn build(nodes: Vec<String>, quorum: usize) -> Self {
        let http = Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("hivedexd/0.1")
            .build()
            .expect("reqwest client");
        let cooldown_until_ms = (0..nodes.len()).map(|_| AtomicU64::new(0)).collect();
        Self {
            http,
            nodes,
            quorum,
            cursor: AtomicUsize::new(0),
            started_at: Instant::now(),
            cooldown_until_ms,
        }
    }

    /// POST one JSON-RPC call to one endpoint and deserialize `result` directly into `R`
    /// (no intermediate `Value` tree, no clone), enforcing the 32 MiB body cap.
    async fn call_endpoint<R: DeserializeOwned>(
        &self,
        url: &str,
        payload: &Value,
    ) -> Result<R, EndpointFailure> {
        let fail = |msg: String, payload: bool, rate_limited: bool| EndpointFailure {
            msg,
            payload,
            rate_limited,
        };
        let mut resp = match self.http.post(url).json(payload).send().await {
            Ok(r) if r.status().is_success() => r,
            Ok(r) => {
                let status = r.status();
                return Err(fail(
                    format!("HTTP {status}"),
                    false,
                    status == reqwest::StatusCode::TOO_MANY_REQUESTS,
                ));
            }
            Err(e) => return Err(fail(format!("transport error {e}"), false, false)),
        };
        if let Some(len) = resp.content_length() {
            if len as usize > MAX_RPC_RESPONSE_BYTES {
                return Err(fail(
                    format!("response content-length {len} exceeds 32 MiB cap"),
                    true,
                    false,
                ));
            }
        }
        let mut buf = Vec::new();
        loop {
            match resp.chunk().await {
                Ok(Some(chunk)) => {
                    if buf.len().saturating_add(chunk.len()) > MAX_RPC_RESPONSE_BYTES {
                        return Err(fail(
                            "response body exceeded 32 MiB cap".into(),
                            true,
                            false,
                        ));
                    }
                    buf.extend_from_slice(&chunk);
                }
                Ok(None) => break,
                Err(e) => return Err(fail(format!("body read error: {e}"), false, false)),
            }
        }
        let env: RpcEnvelope<R> = serde_json::from_slice(&buf)
            .map_err(|e| fail(format!("json decode error: {e}"), true, false))?;
        drop(buf);
        if let Some(err) = env.error.filter(|e| !e.is_null()) {
            return Err(fail(format!("rpc error {err}"), false, false));
        }
        env.result
            .ok_or_else(|| fail("missing result field".into(), false, false))
    }

    fn now_ms(&self) -> u64 {
        u64::try_from(self.started_at.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn set_cooldown(&self, idx: usize, duration_ms: u64) {
        let until = self.now_ms().saturating_add(duration_ms);
        self.cooldown_until_ms[idx].store(until, Ordering::Relaxed);
    }

    /// Query distinct endpoints (starting at the sticky cursor, deprioritizing endpoints currently
    /// in rate-limit/error cooldown) and collect successfully decoded results until `done` is
    /// satisfied or every endpoint has been tried.
    async fn collect<R, T, D, S>(
        &self,
        method: &str,
        params: Value,
        decode: D,
        mut done: S,
    ) -> (Vec<(usize, T)>, Option<EndpointFailure>)
    where
        R: DeserializeOwned,
        D: Fn(R) -> Result<T, HiveRpcError>,
        S: FnMut(&[(usize, T)]) -> bool,
    {
        let payload = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params,
        });
        let n = self.nodes.len();
        let start = self.cursor.load(Ordering::Relaxed) % n;
        let now_ms = self.now_ms();
        let mut ready: Vec<usize> = Vec::with_capacity(n);
        let mut cooled: Vec<usize> = Vec::new();
        for offset in 0..n {
            let idx = (start + offset) % n;
            if self.cooldown_until_ms[idx].load(Ordering::Relaxed) <= now_ms {
                ready.push(idx);
            } else {
                cooled.push(idx);
            }
        }
        ready.extend(cooled);

        let mut results: Vec<(usize, T)> = Vec::new();
        let mut last_fail: Option<EndpointFailure> = None;
        let mut saw_payload_fail = false;

        let mut handle_outcome = |idx: usize, res: Result<R, EndpointFailure>| -> bool {
            let url = &self.nodes[idx];
            match res {
                Ok(raw) => match decode(raw) {
                    Ok(val) => {
                        self.cooldown_until_ms[idx].store(0, Ordering::Relaxed);
                        results.push((idx, val));
                        return done(&results);
                    }
                    Err(e) => {
                        warn!(url, method, error = %e, "hive rpc returned invalid/malformed payload, rotating");
                        last_fail = Some(EndpointFailure {
                            msg: format!("{url}: {e}"),
                            payload: false,
                            rate_limited: false,
                        });
                    }
                },
                Err(f) => {
                    if !f.payload {
                        let cd = if f.rate_limited {
                            RATE_LIMIT_COOLDOWN_MS
                        } else {
                            ENDPOINT_ERROR_COOLDOWN_MS
                        };
                        self.set_cooldown(idx, cd);
                    }
                    warn!(url, method, error = %f.msg, "hive rpc endpoint failed, rotating");
                    saw_payload_fail |= f.payload;
                    last_fail = Some(EndpointFailure {
                        msg: format!("{url}: {}", f.msg),
                        payload: f.payload,
                        rate_limited: f.rate_limited,
                    });
                }
            }
            false
        };

        // Fast path for quorum == 2: query the top 2 ready endpoints concurrently so healthy
        // batches finish in 1 RTT instead of 2 sequential RTTs.
        let mut start_pos = 0usize;
        if self.quorum == 2 && ready.len() >= 2 {
            let (idx0, idx1) = (ready[0], ready[1]);
            let (r0, r1) = tokio::join!(
                self.call_endpoint::<R>(&self.nodes[idx0], &payload),
                self.call_endpoint::<R>(&self.nodes[idx1], &payload),
            );
            start_pos = 2;
            let done0 = handle_outcome(idx0, r0);
            let done1 = handle_outcome(idx1, r1);
            if done0 || done1 {
                start_pos = ready.len();
            }
        }

        for &idx in &ready[start_pos..] {
            let r = self.call_endpoint::<R>(&self.nodes[idx], &payload).await;
            if handle_outcome(idx, r) {
                break;
            }
        }
        if let Some(f) = last_fail.as_mut() {
            f.payload |= saw_payload_fail;
        }
        (results, last_fail)
    }

    fn no_result_error(&self, fail: Option<EndpointFailure>) -> HiveRpcError {
        match fail {
            Some(f) if f.payload => HiveRpcError::Payload(f.msg),
            Some(f) => HiveRpcError::AllNodesFailed(f.msg),
            None => HiveRpcError::AllNodesFailed("no endpoints configured".into()),
        }
    }

    /// Dynamic global properties confirmed by an agreeing cluster of `quorum` distinct endpoints
    /// whose reported `last_irreversible_block_num` values are within `MAX_DGP_SPREAD_BLOCKS`.
    /// Returns the minimum LIB/head within that agreeing cluster so a single lagging or lying
    /// endpoint can neither push sync past real LIB nor stall sync by reporting an ancient LIB.
    pub async fn get_dynamic_global_properties(
        &self,
    ) -> Result<DynamicGlobalProperties, HiveRpcError> {
        let quorum = self.quorum;
        let (results, fail) = self
            .collect(
                "condenser_api.get_dynamic_global_properties",
                json!([]),
                |dgp: DynamicGlobalProperties| {
                    if dgp.last_irreversible_block_num == 0
                        || dgp.last_irreversible_block_num > dgp.head_block_number
                    {
                        return Err(HiveRpcError::Decode(format!(
                            "inconsistent DGP: lib={} head={}",
                            dgp.last_irreversible_block_num, dgp.head_block_number
                        )));
                    }
                    Ok(dgp)
                },
                |r| dgp_quorum_cluster(r, quorum).is_some(),
            )
            .await;
        if results.is_empty() {
            return Err(self.no_result_error(fail));
        }
        let Some(cluster) = dgp_quorum_cluster(&results, quorum) else {
            let detail: Vec<String> = results
                .iter()
                .map(|(i, d)| format!("{}=>lib={}", self.nodes[*i], d.last_irreversible_block_num))
                .collect();
            warn!(
                answers = ?detail,
                quorum,
                "HIVE RPC ENDPOINTS DISAGREE on dynamic global properties; refusing to accept unconfirmed LIB"
            );
            return Err(HiveRpcError::QuorumNotReached(format!(
                "only {} endpoint(s) returned DGP without an agreeing cluster of {quorum} within {MAX_DGP_SPREAD_BLOCKS} blocks",
                results.len()
            )));
        };
        let first = cluster[0];
        self.cursor.store(results[first].0, Ordering::Relaxed);
        let mut out = results[first].1.clone();
        for &pos in &cluster[1..] {
            let d = &results[pos].1;
            out.last_irreversible_block_num =
                out.last_irreversible_block_num.min(d.last_irreversible_block_num);
            out.head_block_number = out.head_block_number.min(d.head_block_number);
        }
        Ok(out)
    }

    /// Fetch `[starting_block_num .. starting_block_num + count)` via `block_api.get_block_range`.
    /// Validates block_id prefix, required header fields, and intra-batch `previous` hash links,
    /// then requires `quorum` distinct endpoints to return the identical decoded batch
    /// (same block ids, hash links, transaction ids and decoded operations).
    pub async fn get_block_range(
        &self,
        starting_block_num: u64,
        count: u32,
    ) -> Result<Vec<HiveBlock>, HiveRpcError> {
        let count = count.clamp(1, MAX_BLOCK_BATCH);
        let quorum = self.quorum;
        let (mut results, fail) = self
            .collect(
                "block_api.get_block_range",
                json!({
                    "starting_block_num": starting_block_num,
                    "count": count,
                }),
                |res: BlockRangeResult| decode_block_range(starting_block_num, count, res.blocks),
                |r| quorum_group(r, quorum).is_some(),
            )
            .await;
        if results.is_empty() {
            return Err(self.no_result_error(fail));
        }
        let end = starting_block_num + u64::from(count) - 1;
        let distinct_answers = {
            let mut reps: Vec<&Vec<HiveBlock>> = Vec::new();
            for (_, b) in &results {
                if !reps.contains(&b) {
                    reps.push(b);
                }
            }
            reps.len()
        };
        // A shorter answer that is a prefix of another is a lagging node, not a conflict.
        let conflict = results.iter().any(|(_, a)| {
            results
                .iter()
                .any(|(_, b)| !a.starts_with(b) && !b.starts_with(a))
        });
        if conflict {
            let detail: Vec<String> = results
                .iter()
                .map(|(i, b)| {
                    let last = b.last().map(|x| x.block_id.as_str()).unwrap_or("-");
                    format!("{}=>{}blocks/last_id={last}", self.nodes[*i], b.len())
                })
                .collect();
            error!(
                start = starting_block_num,
                end,
                answers = ?detail,
                "HIVE RPC ENDPOINTS DISAGREE on block contents; refusing to apply any batch without quorum"
            );
        }
        let Some(winner) = quorum_group(&results, quorum) else {
            return Err(HiveRpcError::QuorumNotReached(format!(
                "blocks {starting_block_num}..={end}: {} endpoint(s) answered, {distinct_answers} distinct answer(s), need {quorum} identical",
                results.len()
            )));
        };
        let (idx, blocks) = results.swap_remove(winner);
        self.cursor.store(idx, Ordering::Relaxed);
        debug!(
            starting_block_num,
            count = blocks.len(),
            quorum,
            "fetched quorum-confirmed hive block range"
        );
        Ok(blocks)
    }
}

/// Indices of at least `quorum` DGP results whose `last_irreversible_block_num` values all lie
/// within `MAX_DGP_SPREAD_BLOCKS` of each other. Picks the highest-LIB agreeing cluster when
/// multiple exist so a lagging cluster cannot stall sync.
fn dgp_quorum_cluster(
    results: &[(usize, DynamicGlobalProperties)],
    quorum: usize,
) -> Option<Vec<usize>> {
    if results.len() < quorum {
        return None;
    }
    let mut ordered: Vec<(u64, usize)> = results
        .iter()
        .enumerate()
        .map(|(pos, (_, d))| (d.last_irreversible_block_num, pos))
        .collect();
    ordered.sort_by_key(|(lib, _)| *lib);
    // Sliding window from highest LIB downward: find the highest cluster of size >= quorum
    // whose max - min <= MAX_DGP_SPREAD_BLOCKS.
    let mut best: Option<Vec<usize>> = None;
    let mut right = ordered.len();
    while right >= quorum {
        let hi = ordered[right - 1].0;
        let mut left = right - 1;
        while left > 0 && hi.saturating_sub(ordered[left - 1].0) <= MAX_DGP_SPREAD_BLOCKS {
            left -= 1;
        }
        if right - left >= quorum {
            best = Some(ordered[left..right].iter().map(|(_, pos)| *pos).collect());
            break;
        }
        right -= 1;
    }
    best
}

/// Index of a result whose decoded batch is identical to at least `quorum - 1` others.
fn quorum_group(results: &[(usize, Vec<HiveBlock>)], quorum: usize) -> Option<usize> {
    (0..results.len()).find(|&i| {
        results.iter().filter(|(_, b)| *b == results[i].1).count() >= quorum
    })
}

fn decode_block_range(
    starting_block_num: u64,
    count: u32,
    raw_blocks: Vec<RawBlock>,
) -> Result<Vec<HiveBlock>, HiveRpcError> {
    if raw_blocks.is_empty() {
        return Err(HiveRpcError::Decode(format!(
            "empty blocks array for starting_block_num={starting_block_num}"
        )));
    }
    if raw_blocks.len() > count as usize {
        return Err(HiveRpcError::Decode(format!(
            "returned {} blocks, exceeding requested count {count}",
            raw_blocks.len()
        )));
    }
    let mut out: Vec<HiveBlock> = Vec::with_capacity(raw_blocks.len());
    for (i, b) in raw_blocks.into_iter().enumerate() {
        let block_num = starting_block_num
            .checked_add(i as u64)
            .ok_or_else(|| HiveRpcError::Decode("block_num overflow".into()))?;
        let blk = decode_block(block_num, b)?;
        if let Some(prev_blk) = out.last() {
            if blk.previous != prev_blk.block_id {
                return Err(HiveRpcError::Decode(format!(
                    "broken intra-batch hash link at block {block_num}"
                )));
            }
        }
        out.push(blk);
    }
    Ok(out)
}

fn is_valid_hive_block_hash(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn decode_block(block_num: u64, v: RawBlock) -> Result<HiveBlock, HiveRpcError> {
    let block_id = v
        .block_id
        .filter(|s| is_valid_hive_block_hash(s))
        .ok_or_else(|| HiveRpcError::Decode(format!("invalid or missing block_id at {block_num}")))?
        .to_ascii_lowercase();

    // Hive block_id bytes 0..4 encode the big-endian u32 block number.
    let prefix_num = u32::from_str_radix(&block_id[..8], 16)
        .map_err(|_| HiveRpcError::Decode(format!("unparseable block_id prefix at {block_num}")))?;
    if u64::from(prefix_num) != block_num {
        return Err(HiveRpcError::Decode(format!(
            "block_id prefix {prefix_num} does not match expected block_num {block_num}"
        )));
    }

    let previous = v
        .previous
        .filter(|s| is_valid_hive_block_hash(s))
        .ok_or_else(|| HiveRpcError::Decode(format!("invalid or missing previous at {block_num}")))?
        .to_ascii_lowercase();

    let timestamp = v
        .timestamp
        .filter(|s| !s.is_empty())
        .ok_or_else(|| HiveRpcError::Decode(format!("missing timestamp at {block_num}")))?;

    let witness = v
        .witness
        .filter(|s| !s.is_empty())
        .ok_or_else(|| HiveRpcError::Decode(format!("missing witness at {block_num}")))?;

    let raw_txs = v
        .transactions
        .ok_or_else(|| HiveRpcError::Decode(format!("missing transactions array at {block_num}")))?;
    let tx_ids = v.transaction_ids;
    if let Some(ids) = &tx_ids {
        // Cheap structural cross-check: one well-formed 20-byte id per transaction.
        // (Recomputing ids/merkle root needs full Hive binary tx serialization; cross-endpoint
        // quorum on the decoded batch is what binds ids to contents.)
        if ids.len() != raw_txs.len() {
            return Err(HiveRpcError::Decode(format!(
                "transaction_ids count {} != transactions count {} at {block_num}",
                ids.len(),
                raw_txs.len()
            )));
        }
        if !ids.iter().all(|id| is_valid_hive_block_hash(id)) {
            return Err(HiveRpcError::Decode(format!(
                "malformed transaction id at {block_num}"
            )));
        }
    }

    let mut transactions = Vec::with_capacity(raw_txs.len());
    for (idx, tx) in raw_txs.into_iter().enumerate() {
        let tx_id = tx_ids
            .as_ref()
            .and_then(|ids| ids.get(idx).cloned())
            .or(tx.transaction_id)
            .unwrap_or_else(|| format!("{block_num}:{idx}"));

        let operations = tx.operations.iter().map(decode_operation).collect();
        transactions.push(HiveTransaction { tx_id, operations });
    }

    Ok(HiveBlock {
        block_num,
        block_id,
        previous,
        timestamp,
        witness,
        transactions,
    })
}

fn decode_operation(op: &Value) -> HiveOperation {
    // Support both HF26 `{ "type": "transfer_operation", "value": {...} }`
    // and legacy `["transfer", {...}]` encodings.
    let (op_type, val) = if let Some(arr) = op.as_array() {
        if arr.len() == 2 {
            (arr[0].as_str().unwrap_or(""), &arr[1])
        } else {
            return HiveOperation::Other;
        }
    } else if let Some(obj) = op.as_object() {
        let t = obj.get("type").and_then(|x| x.as_str()).unwrap_or("");
        let v = match obj.get("value") {
            Some(v) => v,
            None => return HiveOperation::Other,
        };
        (t, v)
    } else {
        return HiveOperation::Other;
    };

    match op_type {
        "custom_json" | "custom_json_operation" => {
            let id = val
                .get("id")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let required_auths = parse_str_vec(val.get("required_auths"));
            let required_posting_auths = parse_str_vec(val.get("required_posting_auths"));
            let json = val
                .get("json")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            HiveOperation::CustomJson(CustomJsonOp {
                id,
                required_auths,
                required_posting_auths,
                json,
            })
        }
        "transfer" | "transfer_operation" => {
            let from = val
                .get("from")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let to = val
                .get("to")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let memo = val
                .get("memo")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let Some((amount_raw, asset)) = val.get("amount").and_then(decode_hive_amount) else {
                return HiveOperation::Other;
            };
            HiveOperation::Transfer(L1TransferOp {
                from,
                to,
                amount_raw,
                asset,
                memo,
            })
        }
        "delegate_vesting_shares" | "delegate_vesting_shares_operation" => {
            let delegator = val
                .get("delegator")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let delegatee = val
                .get("delegatee")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let Some(vesting_shares_raw) = val.get("vesting_shares").and_then(decode_vests_amount)
            else {
                return HiveOperation::Other;
            };
            HiveOperation::DelegateVestingShares(L1DelegateVestsOp {
                delegator,
                delegatee,
                vesting_shares_raw,
            })
        }
        "limit_order_create" | "limit_order_create_operation" => {
            let owner = val
                .get("owner")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let orderid = val.get("orderid").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
            let Some((amount_to_sell_raw, sell_asset)) =
                val.get("amount_to_sell").and_then(decode_hive_amount)
            else {
                return HiveOperation::Other;
            };
            let Some((min_to_receive_raw, receive_asset)) =
                val.get("min_to_receive").and_then(decode_hive_amount)
            else {
                return HiveOperation::Other;
            };
            let fill_or_kill = val
                .get("fill_or_kill")
                .and_then(|x| x.as_bool())
                .unwrap_or(false);
            HiveOperation::LimitOrderCreate(L1LimitOrderCreateOp {
                owner,
                orderid,
                amount_to_sell_raw,
                sell_asset,
                min_to_receive_raw,
                receive_asset,
                fill_or_kill,
            })
        }
        "limit_order_cancel" | "limit_order_cancel_operation" => {
            let owner = val
                .get("owner")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let orderid = val.get("orderid").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
            HiveOperation::LimitOrderCancel(L1LimitOrderCancelOp { owner, orderid })
        }
        _ => HiveOperation::Other,
    }
}

fn decode_hive_amount(v: &Value) -> Option<(u128, L1Asset)> {
    // Legacy string: "50.000 HIVE"
    if let Some(s) = v.as_str() {
        return parse_hive_l1_amount(s).ok();
    }
    // HF26 NAI object: { "amount": "50000", "precision": 3, "nai": "@@000000021" }
    let obj = v.as_object()?;
    let amt_str = obj.get("amount")?.as_str()?;
    let precision = obj.get("precision")?.as_u64()?;
    let nai = obj.get("nai")?.as_str()?;
    if precision != 3 {
        return None;
    }
    let asset = match nai {
        "@@000000021" => L1Asset::Hive,
        "@@000000013" => L1Asset::Hbd,
        _ => return None,
    };
    let amount_raw = amt_str.parse::<u128>().ok()?;
    Some((amount_raw, asset))
}

fn decode_vests_amount(v: &Value) -> Option<u128> {
    // Legacy string: "12345.678901 VESTS"
    if let Some(s) = v.as_str() {
        return parse_hive_vests_amount(s).ok();
    }
    // HF26 NAI object: { "amount": "12345678901", "precision": 6, "nai": "@@000000037" }
    let obj = v.as_object()?;
    let amt_str = obj.get("amount")?.as_str()?;
    let precision = obj.get("precision")?.as_u64()?;
    let nai = obj.get("nai")?.as_str()?;
    if precision != 6 || nai != "@@000000037" {
        return None;
    }
    amt_str.parse::<u128>().ok()
}

fn parse_str_vec(v: Option<&Value>) -> Vec<String> {
    v.and_then(|x| x.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|s| s.as_str().map(|st| st.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_id(bn: u32) -> String {
        format!("{bn:08x}{:032x}", 0xabcdefu64)
    }

    fn dec(block_num: u64, v: Value) -> Result<HiveBlock, HiveRpcError> {
        let raw: RawBlock =
            serde_json::from_value(v).map_err(|e| HiveRpcError::Decode(e.to_string()))?;
        decode_block(block_num, raw)
    }

    #[test]
    fn decode_hf26_and_legacy_ops() {
        let block = json!({
            "block_id": mk_id(90_000_000),
            "previous": mk_id(89_999_999),
            "timestamp": "2026-12-14T18:00:00",
            "witness": "blocktrades",
            "transaction_ids": [format!("{:040x}", 0xa), format!("{:040x}", 0xb)],
            "transactions": [
                {
                    "operations": [
                        {
                            "type": "transfer_operation",
                            "value": {
                                "from": "alice",
                                "to": "null",
                                "amount": { "amount": "25000", "precision": 3, "nai": "@@000000021" },
                                "memo": "hivedex:reserve-burn:PIZZA"
                            }
                        },
                        {
                            "type": "custom_json_operation",
                            "value": {
                                "id": "hivedex",
                                "required_auths": ["alice"],
                                "required_posting_auths": [],
                                "json": "{\"op\":\"token.renounce_mint\",\"symbol\":\"PIZZA\"}"
                            }
                        }
                    ]
                },
                {
                    "operations": [
                        ["transfer", {
                            "from": "bob",
                            "to": "alice",
                            "amount": "25.000 HBD",
                            "memo": "hivedex:fill:1"
                        }]
                    ]
                }
            ]
        });

        let decoded = dec(90_000_000, block).unwrap();
        assert_eq!(decoded.witness, "blocktrades");
        assert_eq!(decoded.previous, mk_id(89_999_999));
        assert_eq!(decoded.transactions.len(), 2);
        match &decoded.transactions[0].operations[0] {
            HiveOperation::Transfer(t) => {
                assert_eq!(t.amount_raw, 25_000);
                assert_eq!(t.asset, L1Asset::Hive);
            }
            _ => panic!("expected transfer"),
        }
        match &decoded.transactions[1].operations[0] {
            HiveOperation::Transfer(t) => {
                assert_eq!(t.amount_raw, 25_000);
                assert_eq!(t.asset, L1Asset::Hbd);
            }
            _ => panic!("expected legacy transfer"),
        }
    }

    #[test]
    fn decode_block_rejects_malformed_or_mismatched_headers() {
        // Missing fields
        assert!(dec(90_000_000, json!({})).is_err());
        // Wrong block_id prefix (90_000_001 instead of 90_000_000)
        let bad_prefix = json!({
            "block_id": mk_id(90_000_001),
            "previous": mk_id(89_999_999),
            "timestamp": "2026-12-14T18:00:00",
            "witness": "blocktrades",
            "transactions": []
        });
        assert!(dec(90_000_000, bad_prefix).is_err());
        // Missing transactions array
        let no_txs = json!({
            "block_id": mk_id(90_000_000),
            "previous": mk_id(89_999_999),
            "timestamp": "2026-12-14T18:00:00",
            "witness": "blocktrades"
        });
        assert!(dec(90_000_000, no_txs).is_err());
    }

    #[test]
    fn decode_block_rejects_transaction_id_mismatch() {
        let base = |ids: Value| {
            json!({
                "block_id": mk_id(90_000_000),
                "previous": mk_id(89_999_999),
                "timestamp": "2026-12-14T18:00:00",
                "witness": "blocktrades",
                "transaction_ids": ids,
                "transactions": [{ "operations": [] }]
            })
        };
        assert!(dec(90_000_000, base(json!([format!("{:040x}", 1)]))).is_ok());
        assert!(dec(90_000_000, base(json!([]))).is_err());
        assert!(dec(90_000_000, base(json!(["not-a-tx-id"]))).is_err());
    }

    #[test]
    fn rpc_url_validation_requires_https_except_loopback() {
        let v = |u: &str, allow: bool| validate_node_urls(&[u.to_string()], allow);
        assert!(v("https://api.hive.blog", false).is_ok());
        assert!(v("http://api.hive.blog", false).is_err());
        assert!(v("http://api.hive.blog", true).is_ok());
        assert!(v("http://localhost:8091", false).is_ok());
        assert!(v("http://127.0.0.1:8091", false).is_ok());
        assert!(v("http://[::1]:8091", false).is_ok());
        assert!(v("ftp://api.hive.blog", true).is_err());
        assert!(v("not a url", false).is_err());
    }

    #[test]
    fn quorum_config_and_dedupe() {
        let dup = vec!["https://a.example".to_string(), "https://a.example/".to_string()];
        assert!(HiveRpcClient::with_quorum(dup.clone(), 2).is_err());
        assert!(HiveRpcClient::with_quorum(dup, 1).is_ok());
        assert!(HiveRpcClient::with_quorum(vec![], 0).is_err());
        assert_eq!(HiveRpcClient::new(vec![]).quorum(), DEFAULT_RPC_QUORUM);
    }

    /// Local JSON-RPC endpoint serving a fixed `get_block_range` batch and LIB.
    async fn mock_node(blocks: Value, lib: u64) -> String {
        use axum::{routing::post, Json, Router};
        let blocks = std::sync::Arc::new(blocks);
        let app = Router::new().route(
            "/",
            post(move |Json(req): Json<Value>| {
                let blocks = std::sync::Arc::clone(&blocks);
                async move {
                    let result = match req["method"].as_str() {
                        Some("block_api.get_block_range") => json!({ "blocks": *blocks }),
                        _ => json!({
                            "head_block_number": lib + 20,
                            "last_irreversible_block_num": lib,
                            "time": "2026-12-14T18:00:00"
                        }),
                    };
                    Json(json!({ "jsonrpc": "2.0", "id": 1, "result": result }))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}")
    }

    fn mock_blocks(custom_json: &str) -> Value {
        json!([
            {
                "block_id": mk_id(90_000_000),
                "previous": mk_id(89_999_999),
                "timestamp": "2026-12-14T18:00:00",
                "witness": "w1",
                "transaction_ids": [format!("{:040x}", 7)],
                "transactions": [{ "operations": [{
                    "type": "custom_json_operation",
                    "value": { "id": "hivedex", "required_auths": ["alice"],
                               "required_posting_auths": [], "json": custom_json }
                }]}]
            },
            {
                "block_id": mk_id(90_000_001),
                "previous": mk_id(90_000_000),
                "timestamp": "2026-12-14T18:00:03",
                "witness": "w2",
                "transaction_ids": [],
                "transactions": []
            }
        ])
    }

    #[tokio::test]
    async fn quorum_rejects_single_lying_endpoint_and_takes_min_lib() {
        let honest = mock_blocks(r#"{"op":"token.renounce_mint","symbol":"PIZZA"}"#);
        // Same block ids and hash links, injected op contents: ids alone cannot catch this.
        let forged = mock_blocks(r#"{"op":"token.transfer","to":"mallory","amount":"999"}"#);
        let liar = mock_node(forged, 10_000_000).await;
        let a = mock_node(honest.clone(), 90_000_005).await;
        let b = mock_node(honest, 90_000_003).await;

        // Liar + one honest endpoint: no quorum, nothing returned to apply.
        let c = HiveRpcClient::with_quorum(vec![liar.clone(), a.clone()], 2).unwrap();
        let err = c.get_block_range(90_000_000, 2).await.unwrap_err();
        assert!(matches!(err, HiveRpcError::QuorumNotReached(_)), "{err}");

        // Liar is outvoted by two agreeing endpoints.
        let c = HiveRpcClient::with_quorum(vec![liar.clone(), a.clone(), b.clone()], 2).unwrap();
        let blocks = c.get_block_range(90_000_000, 2).await.unwrap();
        match &blocks[0].transactions[0].operations[0] {
            HiveOperation::CustomJson(cj) => assert!(cj.json.contains("renounce_mint")),
            other => panic!("unexpected op {other:?}"),
        }

        // Conflicting DGP (liar vs 1 honest) must fail quorum rather than stalling at the liar's LIB.
        let c = HiveRpcClient::with_quorum(vec![a.clone(), liar.clone()], 2).unwrap();
        let err = c.get_dynamic_global_properties().await.unwrap_err();
        assert!(matches!(err, HiveRpcError::QuorumNotReached(_)), "{err}");

        // With 2 honest endpoints + 1 liar reporting an ancient LIB, the liar is outvoted and
        // the minimum LIB of the agreeing cluster is returned.
        let c = HiveRpcClient::with_quorum(vec![liar, a, b.clone()], 2).unwrap();
        let dgp = c.get_dynamic_global_properties().await.unwrap();
        assert_eq!(dgp.last_irreversible_block_num, 90_000_003);

        // Quorum 1 is single-endpoint trust (explicit opt-out).
        let c = HiveRpcClient::with_quorum(vec![b], 1).unwrap();
        assert_eq!(c.get_dynamic_global_properties().await.unwrap().last_irreversible_block_num, 90_000_003);
    }

    #[tokio::test]
    async fn rate_limited_endpoint_enters_cooldown_and_is_skipped_on_subsequent_calls() {
        use std::sync::Arc;

        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);
        let app = axum::Router::new().route(
            "/",
            axum::routing::post(move || {
                let hits_srv = Arc::clone(&hits_srv);
                async move {
                    hits_srv.fetch_add(1, Ordering::Relaxed);
                    axum::http::StatusCode::TOO_MANY_REQUESTS
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let limited = format!("http://{addr}");

        let honest = mock_blocks(r#"{"op":"token.renounce_mint","symbol":"PIZZA"}"#);
        let a = mock_node(honest.clone(), 90_000_005).await;
        let b = mock_node(honest, 90_000_005).await;

        let c = HiveRpcClient::with_quorum(vec![limited, a, b], 2).unwrap();
        // First call hits the 429 node once, puts it into cooldown, and reaches quorum on (a, b).
        assert_eq!(c.get_dynamic_global_properties().await.unwrap().last_irreversible_block_num, 90_000_005);
        assert_eq!(hits.load(Ordering::Relaxed), 1);

        // Subsequent calls must NOT re-hit the rate-limited node while healthy nodes satisfy quorum.
        for _ in 0..3 {
            assert_eq!(c.get_block_range(90_000_000, 2).await.unwrap().len(), 2);
        }
        assert_eq!(hits.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn beacon_merge_prioritizes_healthy_defaults_adds_extra_https_and_rejects_bad_entries() {
        let sample = json!([
            {"endpoint": "https://api.openhive.network", "score": 100, "fail": 0},
            {"endpoint": "https://api.syncad.com", "score": 100, "fail": 0},
            {"endpoint": "https://hive.atexoras.com:2096", "score": 97, "fail": 1},
            {"endpoint": "https://hapi.ecency.com", "score": 0, "fail": 24},
            {"endpoint": "http://insecure.example.com", "score": 100, "fail": 0},
            {"endpoint": "https://127.0.0.1:8080", "score": 100, "fail": 0},
            {"endpoint": "https://localhost:8080", "score": 100, "fail": 0},
            {"endpoint": "https://10.0.0.5", "score": 100, "fail": 0},
        ]);
        let merged = merge_beacon_nodes_with_defaults(&serde_json::to_vec(&sample).unwrap()).unwrap();
        // Tier 1: healthy default syncad before burst-limited openhive
        assert_eq!(merged[0], "https://api.syncad.com");
        assert_eq!(merged[1], "https://api.openhive.network");
        // Tier 2: ALL remaining built-in defaults come BEFORE any untrusted Beacon-only node
        assert!(merged[..DEFAULT_HIVE_NODES.len()]
            .iter()
            .all(|u| DEFAULT_HIVE_NODES.iter().any(|d| d.eq_ignore_ascii_case(u))));
        assert!(merged.iter().any(|u| u == "https://api.hive.blog"));
        assert!(merged.iter().any(|u| u == "https://rpc.mahdiyari.info"));
        // Tier 3: at most 1 healthy extra community witness node discovered via Beacon
        assert_eq!(merged[DEFAULT_HIVE_NODES.len()], "https://hive.atexoras.com:2096");
        assert_eq!(merged.len(), DEFAULT_HIVE_NODES.len() + 1);
        // Dead / insecure / local / IP-literal entries rejected
        assert!(!merged.iter().any(|u| u.contains("ecency")));
        assert!(!merged.iter().any(|u| u.contains("insecure")));
        assert!(!merged.iter().any(|u| u.contains("127.0.0.1")));
        assert!(!merged.iter().any(|u| u.contains("localhost")));
        assert!(!merged.iter().any(|u| u.contains("10.0.0.5")));
    }

    #[test]
    fn compromised_beacon_cannot_occupy_both_quorum_slots() {
        // Compromised Beacon feed omits/downgrades all compiled defaults and injects 5 attacker nodes.
        let evil = json!([
            {"endpoint": "https://api.syncad.com", "score": 0, "fail": 99},
            {"endpoint": "https://api.hive.blog", "score": 0, "fail": 99},
            {"endpoint": "https://evil1.example.com", "score": 100, "fail": 0},
            {"endpoint": "https://evil2.example.com", "score": 100, "fail": 0},
            {"endpoint": "https://evil3.example.com", "score": 100, "fail": 0},
            {"endpoint": "https://evil4.example.com", "score": 100, "fail": 0},
            {"endpoint": "https://evil5.example.com", "score": 100, "fail": 0},
        ]);
        let merged = merge_beacon_nodes_with_defaults(&serde_json::to_vec(&evil).unwrap()).unwrap();
        // All compiled defaults remain ahead of untrusted Beacon-only domains.
        for u in &merged[..DEFAULT_HIVE_NODES.len()] {
            assert!(
                DEFAULT_HIVE_NODES.iter().any(|d| d.eq_ignore_ascii_case(u)),
                "non-default node {u} crept ahead of compiled defaults"
            );
        }
        // Strictly <= 1 non-default Beacon-only domain in the entire list so quorum=2 can never be hijacked.
        let non_defaults: Vec<&String> = merged
            .iter()
            .filter(|u| !DEFAULT_HIVE_NODES.iter().any(|d| d.eq_ignore_ascii_case(u)))
            .collect();
        assert!(non_defaults.len() <= 1, "too many beacon-only nodes: {non_defaults:?}");
    }

    #[tokio::test]
    async fn rpc_and_beacon_clients_refuse_http_redirects() {
        use axum::{http::StatusCode, response::Redirect, routing::any, Router};
        use std::sync::Arc;

        let target_hits = Arc::new(AtomicUsize::new(0));
        let target_hits_srv = Arc::clone(&target_hits);
        let target_app = Router::new().route(
            "/",
            any(move || {
                let h = Arc::clone(&target_hits_srv);
                async move {
                    h.fetch_add(1, Ordering::Relaxed);
                    (StatusCode::OK, "[]")
                }
            }),
        );
        let target_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_url = format!("http://{}/", target_listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(target_listener, target_app).await.unwrap() });

        let redir_target = target_url.clone();
        let redir_app = Router::new().route(
            "/",
            any(move || {
                let t = redir_target.clone();
                async move { Redirect::temporary(&t) }
            }),
        );
        let redir_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let redir_url = format!("http://{}", redir_listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(redir_listener, redir_app).await.unwrap() });

        // 1. HiveRpcClient must NOT follow 307 redirect.
        let client = HiveRpcClient::with_quorum(vec![redir_url.clone()], 1).unwrap();
        assert!(client.get_dynamic_global_properties().await.is_err());

        // 2. Beacon fetcher must NOT follow 307 redirect (falls back to compiled defaults).
        let nodes = fetch_beacon_nodes_with_fallback(&redir_url).await;
        assert_eq!(nodes.len(), DEFAULT_HIVE_NODES.len());

        // Redirect target must have received 0 requests!
        assert_eq!(target_hits.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn live_hive_mainnet_block_range_smoke() {
        let client = HiveRpcClient::new(vec![]);
        let dgp = client.get_dynamic_global_properties().await.unwrap();
        assert!(dgp.last_irreversible_block_num > 80_000_000);
        let start = dgp.last_irreversible_block_num - 10;
        let blocks = client.get_block_range(start, 5).await.unwrap();
        assert_eq!(blocks.len(), 5);
        assert_eq!(blocks[0].block_num, start);
        assert!(!blocks[0].witness.is_empty());
        assert_eq!(blocks[0].block_id.len(), 40);
        assert_eq!(blocks[1].previous, blocks[0].block_id);
    }
}
