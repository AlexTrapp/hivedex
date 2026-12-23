use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use reqwest::Client;
use hive_xylem::errors::BroadcastError;
use hive_xylem::operations::{LimitOrderCreate, Operation};
use hive_xylem::types::HiveTime;
use hive_xylem::Transaction;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::Arc;

/// Hive Mainnet Chain ID as hex (32 bytes), as `hive-xylem` expects it.
pub const HIVE_MAINNET_CHAIN_ID_HEX: &str =
    "beeab0de00000000000000000000000000000000000000000000000000000000";

/// Supported Hive Layer-1 operations signed by `hivedex-mm`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HiveOperation {
    /// Hive L1 `transfer` operation (Graphene op id = 2).
    Transfer {
        from: String,
        to: String,
        /// Exact raw milli-HIVE amount (precision = 3, e.g. `1234` => `"1.234 HIVE"`).
        amount_hive_raw: u128,
        memo: String,
    },
    /// Hive L1 `custom_json` operation (Graphene op id = 18).
    CustomJson {
        required_auths: Vec<String>,
        required_posting_auths: Vec<String>,
        id: String,
        json: String,
    },
    /// Hive L1 `limit_order_create` operation (Graphene op id = 5) for HBD <-> HIVE conversion.
    LimitOrderCreate {
        owner: String,
        orderid: u32,
        amount_to_sell_raw: u128,
        sell_is_hbd: bool,
        min_to_receive_raw: u128,
        receive_is_hbd: bool,
        fill_or_kill: bool,
        expiration_unix: u32,
    },
}

/// Decoded Hive WIF Active (or Posting) private key.
///
/// Keeps the validated WIF so `hive-xylem` can sign with it. Deliberately not `Debug`.
#[derive(Clone)]
pub struct HivePrivateKey {
    wif: String,
}

impl HivePrivateKey {
    /// Decode a standard Base58Check WIF private key (version byte `0x80`) and check that it is
    /// a valid secp256k1 secret.
    pub fn from_wif(wif: &str) -> Result<Self> {
        let wif = wif.trim();
        hive_xylem::wif_to_public_key(wif).map_err(|e| anyhow!("invalid WIF private key: {e}"))?;
        Ok(Self { wif: wif.to_string() })
    }

    fn wif(&self) -> &str {
        &self.wif
    }

    #[cfg(test)]
    pub fn hive_public_key(&self) -> String {
        hive_xylem::wif_to_public_key(&self.wif).expect("validated at construction")
    }
}

/// Recover the Hive `STM...` public key that signed `message` via Hive Keychain `requestSignBuffer`.
/// Hive Keychain hashes `SHA256(message.as_bytes())` and returns a 65-byte compact recoverable signature hex.
pub fn recover_hive_buffer_signer(message: &str, signature_hex: &str) -> Result<String> {
    let raw = hex::decode(signature_hex.trim()).context("signature must be valid hex")?;
    if raw.len() != 65 {
        bail!("expected 65-byte Hive signature, got {} bytes", raw.len());
    }
    let header = raw[0];
    if !(27..=34).contains(&header) {
        bail!("invalid Hive signature recovery header: {header}");
    }
    let digest = Sha256::digest(message.as_bytes());
    hive_xylem::recover_key_from_signature(signature_hex.trim(), &digest)
        .map_err(|e| anyhow!("failed to recover public key from signature: {e}"))
}

/// Sign an arbitrary UTF-8 buffer identically to Hive Keychain `requestSignBuffer` (for tests/CLI).
/// With an empty chain id, `sign_transaction_bytes` hashes exactly `SHA256(message)`.
#[cfg(test)]
pub fn sign_hive_buffer(message: &str, key: &HivePrivateKey) -> Result<String> {
    Ok(hive_xylem::sign_transaction_bytes(
        message.as_bytes(),
        key.wif(),
        "",
    )?)
}

/// Format raw milli-HIVE (`u128`) as `"X.YYY HIVE"`.
pub fn format_hive_l1(raw: u128) -> String {
    let whole = raw / 1_000;
    let frac = raw % 1_000;
    format!("{whole}.{frac:03} HIVE")
}

/// Format raw milli-HBD (`u128`) as `"X.YYY HBD"`.
pub fn format_hbd_l1(raw: u128) -> String {
    let whole = raw / 1_000;
    let frac = raw % 1_000;
    format!("{whole}.{frac:03} HBD")
}

impl HiveOperation {
    /// The matching `hive-xylem` operation. Amounts keep their exact raw integer value.
    pub fn to_xylem(&self) -> Result<Box<dyn Operation>> {
        fn amount(raw: u128, is_hbd: bool) -> Result<String> {
            i64::try_from(raw).context("L1 amount overflows i64")?;
            Ok(if is_hbd { format_hbd_l1(raw) } else { format_hive_l1(raw) })
        }
        Ok(match self {
            HiveOperation::Transfer {
                from,
                to,
                amount_hive_raw,
                memo,
            } => Box::new(hive_xylem::operations::Transfer {
                from: from.clone(),
                to: to.clone(),
                amount: amount(*amount_hive_raw, false)?,
                memo: memo.clone(),
            }),
            HiveOperation::CustomJson {
                required_auths,
                required_posting_auths,
                id,
                json,
            } => Box::new(hive_xylem::operations::CustomJson {
                id: id.clone(),
                json: json.clone(),
                required_auths: required_auths.clone(),
                required_posting_auths: required_posting_auths.clone(),
            }),
            HiveOperation::LimitOrderCreate {
                owner,
                orderid,
                amount_to_sell_raw,
                sell_is_hbd,
                min_to_receive_raw,
                receive_is_hbd,
                fill_or_kill,
                expiration_unix,
            } => Box::new(LimitOrderCreate {
                owner: owner.clone(),
                orderid: *orderid,
                amount_to_sell: amount(*amount_to_sell_raw, *sell_is_hbd)?,
                min_to_receive: amount(*min_to_receive_raw, *receive_is_hbd)?,
                fill_or_kill: *fill_or_kill,
                expiration: HiveTime::from_unix_timestamp(i64::from(*expiration_unix))?,
            }),
        })
    }
}

/// Binary serialization of a Hive transaction body (excluding signatures), via `hive-xylem`.
#[cfg(test)]
pub fn serialize_transaction(
    ref_block_num: u16,
    ref_block_prefix: u32,
    expiration_unix: u32,
    operations: &[HiveOperation],
) -> Result<Vec<u8>> {
    let mut tx = Transaction::new(
        ref_block_num,
        ref_block_prefix,
        HiveTime::from_unix_timestamp(i64::from(expiration_unix))?,
    );
    for op in operations {
        tx.append_op(op.to_xylem()?);
    }
    Ok(tx.to_bytes()?)
}

/// Parse `"YYYY-MM-DDTHH:MM:SS"` (Hive UTC timestamp format) to Unix seconds.
pub fn parse_hive_utc_time(s: &str) -> Result<u64> {
    let s = s.trim().trim_end_matches('Z');
    let (date_part, time_part) = s
        .split_once('T')
        .ok_or_else(|| anyhow!("invalid Hive UTC timestamp: {s}"))?;
    let mut d = date_part.split('-');
    let year: i64 = d.next().ok_or_else(|| anyhow!("missing year"))?.parse()?;
    let month: u32 = d.next().ok_or_else(|| anyhow!("missing month"))?.parse()?;
    let day: u32 = d.next().ok_or_else(|| anyhow!("missing day"))?.parse()?;

    let mut t = time_part.split(':');
    let hour: u64 = t.next().ok_or_else(|| anyhow!("missing hour"))?.parse()?;
    let min: u64 = t.next().ok_or_else(|| anyhow!("missing minute"))?.parse()?;
    let sec: u64 = t.next().ok_or_else(|| anyhow!("missing second"))?.parse()?;

    let days = days_from_civil(year, month, day);
    if days < 0 {
        bail!("timestamp before 1970: {s}");
    }
    Ok((days as u64) * 86_400 + hour * 3_600 + min * 60 + sec)
}

/// Format Unix seconds as `"YYYY-MM-DDTHH:MM:SS"` (Hive UTC timestamp format, no `Z`).
#[cfg(test)]
pub fn format_hive_utc_time(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let rem = unix_secs % 86_400;
    let hour = rem / 3_600;
    let min = (rem % 3_600) / 60;
    let sec = rem % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}")
}

/// Format Unix seconds as `"YYYY-MM-DD"` UTC date key.
pub fn format_utc_date(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}")
}

/// Howard Hinnant's civil-to-days algorithm (exact proleptic Gregorian calendar).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let mp = if m > 2 { m - 3 } else { m + 9 } as u64;
    let doy = (153 * mp + 2) / 5 + (d as u64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    (y, m as u32, d as u32)
}

#[derive(Debug, Deserialize)]
struct RpcEnvelope<T> {
    result: Option<T>,
    error: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DynamicGlobalProperties {
    pub head_block_number: u64,
    pub head_block_id: String,
    pub time: String,
    #[serde(default)]
    pub total_vesting_fund_hive: String,
    #[serde(default)]
    pub total_vesting_shares: String,
    /// Optional 2-node-confirmed TaPoS block reference (set to the lower block when two agreeing
    /// endpoints differ in height and the higher node confirms `lower.head_block_id` via header).
    #[serde(skip)]
    pub tapos_block_number: Option<u64>,
    #[serde(skip)]
    pub tapos_block_id: Option<String>,
}

impl DynamicGlobalProperties {
    /// Returns live HIVE per 1,000,000 VESTS (`MVESTS`), or `None` if fields are absent.
    pub fn hive_per_mvests(&self) -> Option<f64> {
        let (fund_raw, _) = hivedex_protocol::parse_hive_l1_amount(&self.total_vesting_fund_hive).ok()?;
        let vests_raw = hivedex_protocol::parse_hive_vests_amount(&self.total_vesting_shares).ok()?;
        if fund_raw == 0 || vests_raw == 0 {
            return None;
        }
        let fund_hive = (fund_raw as f64) / 1_000.0;
        let total_mvests = (vests_raw as f64) / 1e12;
        let ratio = fund_hive / total_mvests;
        if ratio.is_finite() && ratio > 0.0 {
            Some(ratio)
        } else {
            None
        }
    }
}

/// `broadcast_ops` error returned after the signed transaction was sent to at least one node without a
/// confirmed result (timeout, transport/HTTP error, RPC error). The signed bytes stay valid until their
/// expiration, so callers must account the spend as if it happened and must not sign a replacement
/// before `PENDING_SETTLE_SECS` have passed. Any other `broadcast_ops` error means nothing was signed.
#[derive(Debug)]
pub struct BroadcastOutcomeUnknown(pub String);

impl std::fmt::Display for BroadcastOutcomeUnknown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "broadcast outcome unknown (tx may have been relayed): {}", self.0)
    }
}

impl std::error::Error for BroadcastOutcomeUnknown {}

/// Minimal failover JSON-RPC client for broadcasting signed Hive L1 transactions
/// and querying live account transfer history (anti-double-pay verification).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncomingHiveTransfer {
    pub seq: u64,
    pub tx_id: String,
    pub op_in_trx: u64,
    pub from: String,
    pub amount_hive_raw: u128,
    pub memo: String,
}

fn parse_asset_raw_3(dec: &str) -> Result<u128> {
    let s = dec.trim();
    let (whole, frac) = match s.split_once('.') {
        Some((w, f)) => (w, f),
        None => (s, ""),
    };
    if whole.is_empty() || !whole.chars().all(|c| c.is_ascii_digit()) {
        bail!("invalid HIVE decimal: {dec}");
    }
    if frac.len() > 3 || !frac.chars().all(|c| c.is_ascii_digit()) {
        bail!("invalid HIVE fractional part: {dec}");
    }
    let w: u128 = whole.parse()?;
    let mut f_str = frac.to_string();
    while f_str.len() < 3 {
        f_str.push('0');
    }
    let f: u128 = f_str.parse()?;
    Ok(w.saturating_mul(1_000).saturating_add(f))
}

/// Largest accepted gap between Hive head-block time and the local clock.
pub const MAX_DGP_CLOCK_SKEW_SECS: u64 = 120;
/// Lifetime of a signed transaction after the head-block time it was built from.
const TX_EXPIRATION_SECS: u64 = 60;
/// Local-clock seconds after a pre-commit marker was written by which a transaction signed for it
/// has expired on chain: its lifetime, the accepted clock gap in both directions, and 60s between
/// writing the marker and signing.
pub const PENDING_SETTLE_SECS: u64 = TX_EXPIRATION_SECS + 2 * MAX_DGP_CLOCK_SKEW_SECS + 60;

fn now_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn dgp_time_sane(dgp: &DynamicGlobalProperties, now_unix: u64) -> bool {
    parse_hive_utc_time(&dgp.time).is_ok_and(|t| t.abs_diff(now_unix) <= MAX_DGP_CLOCK_SKEW_SECS)
}

/// Maximum Hive RPC JSON response size accepted by `HiveBroadcaster` (2 MiB).
const MAX_HIVE_RPC_RESP_BYTES: usize = 2 * 1024 * 1024;
/// Hive `condenser_api.get_account_history` bitmask for `transfer` operations (Graphene op id = 2).
const HIVE_OP_FILTER_TRANSFER: u64 = 1 << 2;

/// Verify that `head_block_id` is hex with a 4-byte big-endian prefix matching `head_block_number`.
fn head_block_id_matches_num(head_block_number: u64, head_block_id: &str) -> bool {
    let Ok(bytes) = hex::decode(head_block_id.trim()) else {
        return false;
    };
    if bytes.len() < 4 {
        return false;
    }
    let prefix = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    u64::from(prefix) == (head_block_number & 0xFFFF_FFFF)
}

async fn read_bounded_rpc_json<T: for<'de> Deserialize<'de>>(
    mut resp: reqwest::Response,
    max_bytes: usize,
    node: &str,
) -> Result<T> {
    if let Some(len) = resp.content_length() {
        if len > max_bytes as u64 {
            bail!("{node}: RPC response exceeds {max_bytes} bytes");
        }
    }
    let mut buf = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| anyhow!("{node}: body read error: {e}"))?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            bail!("{node}: RPC response exceeds {max_bytes} bytes");
        }
        buf.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&buf).map_err(|e| anyhow!("{node}: decode error: {e}"))
}

/// The higher-head sample of two endpoints' dynamic global properties when they describe the same
/// chain: matching block-id prefixes, heads within 100 blocks, monotonic times consistent with the
/// head gap (identical id and time at the same head), chain times close to the local clock, and
/// `hive_per_mvests()` agreeing within 1% (taking the lower ratio defensively).
fn agree_dgp(
    a: &DynamicGlobalProperties,
    b: &DynamicGlobalProperties,
    now_unix: u64,
) -> Option<DynamicGlobalProperties> {
    const MAX_HEAD_SPREAD: u64 = 100;
    const MISSED_BLOCK_SLACK_SECS: u64 = 30;
    if !head_block_id_matches_num(a.head_block_number, &a.head_block_id)
        || !head_block_id_matches_num(b.head_block_number, &b.head_block_id)
    {
        return None;
    }
    let (lower, higher) = if b.head_block_number >= a.head_block_number {
        (a, b)
    } else {
        (b, a)
    };
    let gap = higher.head_block_number - lower.head_block_number;
    if gap > MAX_HEAD_SPREAD {
        return None;
    }
    let low_t = parse_hive_utc_time(&lower.time).ok()?;
    let high_t = parse_hive_utc_time(&higher.time).ok()?;
    let consistent = if gap == 0 {
        high_t == low_t
            && lower
                .head_block_id
                .trim()
                .eq_ignore_ascii_case(higher.head_block_id.trim())
    } else {
        high_t >= low_t && (high_t - low_t) <= gap * 3 + MISSED_BLOCK_SLACK_SECS
    };
    if !consistent || !dgp_time_sane(higher, now_unix) {
        return None;
    }

    let mut out = higher.clone();
    let lower_has_vests =
        !lower.total_vesting_fund_hive.is_empty() || !lower.total_vesting_shares.is_empty();
    let higher_has_vests =
        !higher.total_vesting_fund_hive.is_empty() || !higher.total_vesting_shares.is_empty();
    if lower_has_vests || higher_has_vests {
        let r_low = lower.hive_per_mvests()?;
        let r_high = higher.hive_per_mvests()?;
        let hi = r_low.max(r_high);
        if (r_low - r_high).abs() / hi > 0.01 {
            return None;
        }
        // Defensively keep the lower HIVE/MVESTS ratio so a single node cannot inflate HP floors.
        if r_low < r_high {
            out.total_vesting_fund_hive = lower.total_vesting_fund_hive.clone();
            out.total_vesting_shares = lower.total_vesting_shares.clone();
        }
    }
    Some(out)
}

/// Witness median price (`HBD per 1 HIVE`) from one or two endpoints' answers: every answer must be
/// usable and, since the feed changes at most hourly, within 1% of the others. Returns the lowest.
fn agreed_median_feed(feeds: &[Value]) -> Result<f64> {
    let mut prices = Vec::with_capacity(feeds.len());
    for feed in feeds {
        let base_str = feed
            .get("base")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow!("median feed missing base"))?;
        let quote_str = feed
            .get("quote")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow!("median feed missing quote"))?;
        let (base_raw, _) = hivedex_protocol::parse_hive_l1_amount(base_str)
            .map_err(|e| anyhow!("invalid feed base {base_str}: {e}"))?;
        let (quote_raw, _) = hivedex_protocol::parse_hive_l1_amount(quote_str)
            .map_err(|e| anyhow!("invalid feed quote {quote_str}: {e}"))?;
        if base_raw == 0 || quote_raw == 0 {
            bail!("zero witness median feed");
        }
        let price = (base_raw as f64) / (quote_raw as f64);
        if !price.is_finite() || price <= 0.0 {
            bail!("non-finite witness median feed");
        }
        prices.push(price);
    }
    let lowest = prices.iter().copied().fold(f64::INFINITY, f64::min);
    let highest = prices.iter().copied().fold(0.0, f64::max);
    if prices.is_empty() || highest > lowest * 1.01 {
        bail!("endpoints disagree on the witness median feed");
    }
    Ok(lowest)
}

/// Transaction id of a transfer `account -> to` carrying one of `memos` in account-history entries.
fn sent_transfer_in_history(
    entries: &[(u64, Value)],
    account: &str,
    to: &str,
    memos: &[&str],
) -> Option<String> {
    for (_seq, entry) in entries {
        let Some(op_arr) = entry.get("op").and_then(|v| v.as_array()) else {
            continue;
        };
        if op_arr.len() != 2 || op_arr[0].as_str() != Some("transfer") {
            continue;
        }
        let data = &op_arr[1];
        if data.get("from").and_then(|v| v.as_str()) == Some(account)
            && data.get("to").and_then(|v| v.as_str()) == Some(to)
            && data
                .get("memo")
                .and_then(|v| v.as_str())
                .is_some_and(|m| memos.contains(&m))
        {
            let tx_id = entry
                .get("trx_id")
                .and_then(|v| v.as_str())
                .unwrap_or("on-chain")
                .to_string();
            return Some(tx_id);
        }
    }
    None
}

/// What account history says about a transfer this account may have sent since a given time.
#[derive(Debug, PartialEq, Eq)]
pub enum SentTransfer {
    /// On chain, with this transaction id.
    Found(String),
    /// Not sent: enough endpoints with a current head show complete history since then without it.
    Absent,
    Unknown,
}

/// Whether account-history `entries` start safely before `since_unix`, so that a transfer made at
/// or after it cannot be older than the window.
fn history_reaches_back(entries: &[(u64, Value)], since_unix: u64) -> bool {
    let Some((seq, oldest)) = entries.iter().min_by_key(|(seq, _)| *seq) else {
        return false;
    };
    *seq == 0
        || oldest
            .get("timestamp")
            .and_then(|v| v.as_str())
            .and_then(|t| parse_hive_utc_time(t).ok())
            .is_some_and(|t| t.saturating_add(MAX_DGP_CLOCK_SKEW_SECS) < since_unix)
}

/// Verdict over the account histories of the endpoints that qualified, of which `want` are needed.
fn sent_transfer_verdict(
    answers: &[Vec<(u64, Value)>],
    want: usize,
    account: &str,
    to: &str,
    memos: &[&str],
    since_unix: u64,
) -> SentTransfer {
    if let Some(tx_id) = answers
        .iter()
        .find_map(|entries| sent_transfer_in_history(entries, account, to, memos))
    {
        return SentTransfer::Found(tx_id);
    }
    if want > 0
        && answers.len() >= want
        && answers.iter().all(|entries| history_reaches_back(entries, since_unix))
    {
        SentTransfer::Absent
    } else {
        SentTransfer::Unknown
    }
}

/// Whether an endpoint's head is current and far enough past `since_unix` that a transaction signed
/// for a marker written then has expired, with room for its block to reach account history.
fn node_settled(dgp: &DynamicGlobalProperties, since_unix: u64, now_unix: u64) -> bool {
    dgp_time_sane(dgp, now_unix)
        && parse_hive_utc_time(&dgp.time)
            .is_ok_and(|head| head >= since_unix.saturating_add(PENDING_SETTLE_SECS))
}

/// Incoming native HIVE transfers to `account` in account-history entries (oldest first).
fn incoming_hive_transfers(entries: &[(u64, Value)], account: &str) -> Vec<IncomingHiveTransfer> {
    let mut out = Vec::new();
    for (seq, entry) in entries {
        let Some(op_arr) = entry.get("op").and_then(|v| v.as_array()) else {
            continue;
        };
        if op_arr.len() != 2 || op_arr[0].as_str() != Some("transfer") {
            continue;
        }
        let data = &op_arr[1];
        if data.get("to").and_then(|v| v.as_str()) != Some(account) {
            continue;
        }
        let Some(amount_str) = data.get("amount").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(hive_dec) = amount_str.strip_suffix(" HIVE") else {
            continue;
        };
        let Ok(amount_hive_raw) = parse_asset_raw_3(hive_dec) else {
            continue;
        };
        if amount_hive_raw == 0 {
            continue;
        }
        let from = data
            .get("from")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let memo = data
            .get("memo")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let tx_id = entry
            .get("trx_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let op_in_trx = entry.get("op_in_trx").and_then(|v| v.as_u64()).unwrap_or(0);
        out.push(IncomingHiveTransfer {
            seq: *seq,
            tx_id,
            op_in_trx,
            from,
            amount_hive_raw,
            memo,
        });
    }
    out
}

/// Entries of `first` that a second endpoint reports identically on consensus fields
/// (`tx_id`, `op_in_trx`, `from`, `amount_hive_raw`, `memo`), ignoring node-local account-history
/// `seq` offsets which legitimately differ across HAF/hived backends due to virtual-op indexing.
fn keep_confirmed_transfers(
    mut first: Vec<IncomingHiveTransfer>,
    second: &[IncomingHiveTransfer],
) -> Vec<IncomingHiveTransfer> {
    first.retain(|a| {
        !a.tx_id.is_empty()
            && second.iter().any(|b| {
                a.tx_id == b.tx_id
                    && a.op_in_trx == b.op_in_trx
                    && a.from == b.from
                    && a.amount_hive_raw == b.amount_hive_raw
                    && a.memo == b.memo
            })
    });
    first
}

#[derive(Clone)]
pub struct HiveBroadcaster {
    client: Client,
    /// Signs-and-broadcast path (`hive-xylem`), same nodes and limits as `client`.
    xylem: Arc<hive_xylem::Client>,
    nodes: Vec<String>,
}

impl HiveBroadcaster {
    pub fn new(nodes: Vec<String>) -> Result<Self> {
        let mut deduped = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        for raw in nodes {
            let trimmed = raw.trim().trim_end_matches('/').to_string();
            if trimmed.is_empty() {
                continue;
            }
            let lower = trimmed.to_ascii_lowercase();
            let allowed_scheme = lower.starts_with("https://")
                || lower.starts_with("http://127.0.0.1")
                || lower.starts_with("http://localhost");
            if !allowed_scheme {
                bail!("Hive API node URL must use https:// (got {trimmed})");
            }
            if seen.insert(lower) {
                deduped.push(trimmed);
            }
        }
        if deduped.is_empty() {
            bail!("at least one Hive API node URL is required");
        }
        let client = Client::builder()
            .timeout(Duration::from_secs(12))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("hivedex-mm/0.1")
            .build()?;
        let xylem = hive_xylem::Client::builder(deduped.clone())
            .timeout(Duration::from_secs(12))
            .user_agent("hivedex-mm/0.1")
            .max_response_bytes(MAX_HIVE_RPC_RESP_BYTES)
            .require_https(true)
            .build()?;
        Ok(Self {
            client,
            xylem: Arc::new(xylem),
            nodes: deduped,
        })
    }

    async fn call_node<T: for<'de> Deserialize<'de>>(
        &self,
        node: &str,
        payload: &Value,
    ) -> Result<T> {
        let resp = self
            .client
            .post(node)
            .json(payload)
            .send()
            .await
            .map_err(|e| anyhow!("{node}: request error: {e}"))?;
        let status = resp.status();
        if !status.is_success() {
            bail!("{node}: HTTP {status}");
        }
        let env: RpcEnvelope<T> =
            read_bounded_rpc_json(resp, MAX_HIVE_RPC_RESP_BYTES, node).await?;
        if let Some(err) = env.error {
            bail!("{node} RPC error: {err}");
        }
        env.result
            .ok_or_else(|| anyhow!("{node}: empty RPC result"))
    }

    async fn call<T: for<'de> Deserialize<'de>>(&self, method: &str, params: Value) -> Result<T> {
        let mut last_err = anyhow!("no Hive RPC nodes available");
        let payload = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params,
        });
        for node in &self.nodes {
            match self.call_node::<T>(node, &payload).await {
                Ok(result) => return Ok(result),
                Err(e) => last_err = e,
            }
        }
        Err(last_err)
    }

    /// Answers from two distinct endpoints (one when a single endpoint is configured), for reads
    /// that gate payments: no single endpoint's answer is acted on alone.
    async fn call_two<T: for<'de> Deserialize<'de>>(
        &self,
        method: &str,
        params: Value,
    ) -> Result<Vec<T>> {
        let want = self.nodes.len().min(2);
        let payload = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params,
        });
        let mut out = Vec::with_capacity(want);
        let mut last_err = anyhow!("no Hive RPC nodes available");
        for node in &self.nodes {
            match self.call_node::<T>(node, &payload).await {
                Ok(result) => {
                    out.push(result);
                    if out.len() == want {
                        return Ok(out);
                    }
                }
                Err(e) => last_err = e,
            }
        }
        Err(last_err.context(format!(
            "fewer than {want} Hive RPC endpoint(s) answered `{method}`"
        )))
    }

    /// Confirm that `node`'s block header at `block_num + 1` has `previous == expected_block_id`,
    /// proving that `node` cryptographically agrees on `expected_block_id` at `block_num`.
    async fn node_confirms_block_id(
        &self,
        node: &str,
        block_num: u64,
        expected_block_id: &str,
    ) -> bool {
        let Some(next_blk) = block_num.checked_add(1) else {
            return false;
        };
        let payload = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "condenser_api.get_block_header",
            "params": [next_blk],
        });
        let Ok(hdr) = self.call_node::<Value>(node, &payload).await else {
            return false;
        };
        hdr.get("previous")
            .and_then(|v| v.as_str())
            .is_some_and(|prev| prev.trim().eq_ignore_ascii_case(expected_block_id.trim()))
    }

    /// Dynamic global properties confirmed by at least 2 agreeing Hive RPC endpoints (see
    /// `agree_dgp`) when `>= 2` nodes are configured, with chain time checked against the local
    /// clock. Returns the higher head block of the agreeing pair so a single lagging/lying endpoint
    /// cannot trick expiry checks into paying expired ops, while pinning TaPoS to a 2-node-confirmed
    /// block id so a single malicious endpoint cannot break broadcasts.
    pub async fn get_dynamic_global_properties(&self) -> Result<DynamicGlobalProperties> {
        let now = now_unix_secs();
        if self.nodes.len() < 2 {
            let dgp: DynamicGlobalProperties = self
                .call("condenser_api.get_dynamic_global_properties", json!([]))
                .await?;
            if !head_block_id_matches_num(dgp.head_block_number, &dgp.head_block_id) {
                bail!("Hive head_block_id does not match head_block_number {}", dgp.head_block_number);
            }
            if !dgp_time_sane(&dgp, now) {
                bail!("Hive head time {} is not within {MAX_DGP_CLOCK_SKEW_SECS}s of the local clock", dgp.time);
            }
            return Ok(dgp);
        }
        let payload = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "condenser_api.get_dynamic_global_properties",
            "params": [],
        });
        let mut collected: Vec<(String, DynamicGlobalProperties)> = Vec::new();
        let mut last_err = anyhow!("no Hive RPC nodes available");
        for node in &self.nodes {
            match self.call_node::<DynamicGlobalProperties>(node, &payload).await {
                Ok(dgp) if dgp.head_block_number > 0 => {
                    for (prev_node, prev_dgp) in &collected {
                        let Some(mut agreed) = agree_dgp(prev_dgp, &dgp, now) else {
                            continue;
                        };
                        if prev_dgp.head_block_number != dgp.head_block_number {
                            let (lower_dgp, higher_node) =
                                if dgp.head_block_number > prev_dgp.head_block_number {
                                    (prev_dgp, node.as_str())
                                } else {
                                    (&dgp, prev_node.as_str())
                                };
                            if !self
                                .node_confirms_block_id(
                                    higher_node,
                                    lower_dgp.head_block_number,
                                    &lower_dgp.head_block_id,
                                )
                                .await
                            {
                                last_err = anyhow!(
                                    "{higher_node}: failed to confirm block_id for lower head {}",
                                    lower_dgp.head_block_number
                                );
                                continue;
                            }
                            agreed.tapos_block_number = Some(lower_dgp.head_block_number);
                            agreed.tapos_block_id = Some(lower_dgp.head_block_id.clone());
                        }
                        return Ok(agreed);
                    }
                    collected.push((node.clone(), dgp));
                }
                Ok(_) => last_err = anyhow!("{node}: zero head_block_number"),
                Err(e) => last_err = e,
            }
        }
        bail!(
            "Hive RPC DGP quorum not reached across {} node(s): {last_err}",
            self.nodes.len()
        )
    }

    fn extract_active_pubkeys(accounts: &[Value], account: &str) -> Result<Vec<String>> {
        let Some(acct) = accounts.first() else {
            bail!("Hive account @{account} not found");
        };
        let mut keys = Vec::new();
        let Some(active) = acct.get("active") else {
            return Ok(keys);
        };
        let threshold = active
            .get("weight_threshold")
            .and_then(|v| v.as_u64())
            .unwrap_or(1);
        if threshold == 0 {
            return Ok(keys);
        }
        if let Some(arr) = active.get("key_auths").and_then(|k| k.as_array()) {
            for pair in arr {
                let weight = pair.get(1).and_then(|v| v.as_u64()).unwrap_or(0);
                if weight >= threshold {
                    if let Some(k) = pair.get(0).and_then(|v| v.as_str()) {
                        keys.push(k.to_string());
                    }
                }
            }
        }
        keys.sort();
        keys.dedup();
        Ok(keys)
    }

    /// Fetch authorized `STM...` public keys from `active.key_auths` ONLY whose individual weight
    /// meets or exceeds `active.weight_threshold` (never accepts `posting` keys or below-threshold
    /// multisig keys). Requires 2 distinct Hive RPC endpoints to agree on the exact key set when
    /// `>= 2` endpoints are configured so a single compromised RPC cannot forge operator authority.
    pub async fn get_account_authorized_pubkeys(&self, account: &str) -> Result<Vec<String>> {
        let payload = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "condenser_api.get_accounts",
            "params": [[account]],
        });
        if self.nodes.len() < 2 {
            let accounts: Vec<Value> = self
                .call("condenser_api.get_accounts", json!([[account]]))
                .await?;
            return Self::extract_active_pubkeys(&accounts, account);
        }
        let mut seen: Vec<Vec<String>> = Vec::new();
        let mut last_err = anyhow!("no Hive RPC nodes available");
        for node in &self.nodes {
            match self.call_node::<Vec<Value>>(node, &payload).await {
                Ok(accounts) => match Self::extract_active_pubkeys(&accounts, account) {
                    Ok(keys) => {
                        if seen.contains(&keys) {
                            return Ok(keys);
                        }
                        seen.push(keys);
                    }
                    Err(e) => last_err = e,
                },
                Err(e) => last_err = e,
            }
        }
        bail!(
            "Hive RPC active-authority quorum not reached for @{account}: {last_err}"
        )
    }

    /// Fetch live native L1 `(hive_raw, hbd_raw)` liquid balances for `account`: the lower of two
    /// endpoints' answers for each asset.
    pub async fn get_account_l1_balances(&self, account: &str) -> Result<(u128, u128)> {
        let answers: Vec<Vec<Value>> = self
            .call_two("condenser_api.get_accounts", json!([[account]]))
            .await?;
        let mut lowest = (u128::MAX, u128::MAX);
        for accounts in &answers {
            let Some(acct) = accounts.first() else {
                bail!("Hive account @{account} not found");
            };
            let hive_str = acct
                .get("balance")
                .and_then(|v| v.as_str())
                .unwrap_or("0.000 HIVE");
            let hbd_str = acct
                .get("hbd_balance")
                .and_then(|v| v.as_str())
                .unwrap_or("0.000 HBD");
            let (hive_raw, _) = hivedex_protocol::parse_hive_l1_amount(hive_str)
                .map_err(|e| anyhow!("invalid HIVE balance {hive_str}: {e}"))?;
            let (hbd_raw, _) = hivedex_protocol::parse_hive_l1_amount(hbd_str)
                .map_err(|e| anyhow!("invalid HBD balance {hbd_str}: {e}"))?;
            lowest = (lowest.0.min(hive_raw), lowest.1.min(hbd_raw));
        }
        Ok(lowest)
    }

    /// Fetch current Hive L1 Internal Market lowest Ask price (`HBD per 1 HIVE`): the lower of two
    /// endpoints' answers, which asks for more HIVE per HBD.
    pub async fn get_l1_lowest_ask_hbd_per_hive(&self) -> Result<f64> {
        let tickers: Vec<Value> = self
            .call_two("market_history_api.get_ticker", json!({}))
            .await?;
        let mut lowest = f64::INFINITY;
        for ticker in &tickers {
            let ask_str = ticker
                .get("lowest_ask")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("ticker missing lowest_ask"))?;
            let price: f64 = ask_str.parse().context("invalid lowest_ask")?;
            if !price.is_finite() || price <= 0.0 {
                bail!("non-positive lowest_ask: {ask_str}");
            }
            lowest = lowest.min(price);
        }
        Ok(lowest)
    }

    /// Fetch Hive witness median price feed (`HBD per 1 HIVE`) for internal market sanity checks.
    pub async fn get_l1_median_feed_hbd_per_hive(&self) -> Result<f64> {
        let feeds: Vec<Value> = self
            .call_two("condenser_api.get_current_median_history_price", json!([]))
            .await?;
        agreed_median_feed(&feeds)
    }

    /// Check live Hive L1 account history for an already-sent transfer `account -> to` carrying one of
    /// `memos`. Prevents double-paying even if the bot's local disk was wiped or restored: the
    /// transfer counts as sent when either of two endpoints reports it, and as absent only when two
    /// endpoints both lack it.
    pub async fn find_sent_transfer_by_memo(
        &self,
        account: &str,
        to: &str,
        memos: &[&str],
        limit: u32,
    ) -> Result<Option<String>> {
        let answers: Vec<Vec<(u64, Value)>> = self
            .call_two(
                "condenser_api.get_account_history",
                json!([account, -1, limit, HIVE_OP_FILTER_TRANSFER]),
            )
            .await?;
        Ok(answers
            .iter()
            .find_map(|entries| sent_transfer_in_history(entries, account, to, memos)))
    }

    /// Settle a payment left pending at `since_unix`: whether the transfer `account -> to` carrying
    /// one of `memos` is on chain. Only endpoints whose own head is current and past the settle time
    /// are asked, two of them when two are configured.
    pub async fn sent_transfer_since(
        &self,
        account: &str,
        to: &str,
        memos: &[&str],
        since_unix: u64,
    ) -> SentTransfer {
        let want = self.nodes.len().min(2);
        let rpc = |method: &str, params: Value| {
            json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params })
        };
        let dgp_req = rpc("condenser_api.get_dynamic_global_properties", json!([]));
        let history_req = rpc("condenser_api.get_account_history", json!([account, -1, 1000]));
        let mut answers: Vec<Vec<(u64, Value)>> = Vec::with_capacity(want);
        for node in &self.nodes {
            if answers.len() == want {
                break;
            }
            let Ok(dgp) = self.call_node::<DynamicGlobalProperties>(node, &dgp_req).await else {
                continue;
            };
            if !node_settled(&dgp, since_unix, now_unix_secs()) {
                continue;
            }
            // Read after the head check, so this history is at least as recent as that head.
            if let Ok(entries) = self.call_node(node, &history_req).await {
                answers.push(entries);
            }
        }
        sent_transfer_verdict(&answers, want, account, to, memos, since_unix)
    }

    /// Fetch recent incoming native L1 HIVE transfers to `account` (oldest first) that two endpoints
    /// report identically.
    pub async fn list_recent_incoming_hive_transfers(
        &self,
        account: &str,
        limit: u32,
    ) -> Result<Vec<IncomingHiveTransfer>> {
        let answers: Vec<Vec<(u64, Value)>> = self
            .call_two(
                "condenser_api.get_account_history",
                json!([account, -1, limit, HIVE_OP_FILTER_TRANSFER]),
            )
            .await?;
        let mut confirmed = incoming_hive_transfers(&answers[0], account);
        for entries in &answers[1..] {
            confirmed = keep_confirmed_transfers(confirmed, &incoming_hive_transfers(entries, account));
        }
        Ok(confirmed)
    }

    /// Build, sign, and synchronously broadcast a Hive L1 transaction containing `operations`.
    /// See [`Self::broadcast_ops_before`].
    pub async fn broadcast_ops(
        &self,
        operations: &[HiveOperation],
        key: &HivePrivateKey,
    ) -> Result<String> {
        self.broadcast_ops_before(operations, key, None).await
    }

    /// Build, sign, and synchronously broadcast a Hive L1 transaction containing `operations`.
    /// With `max_head_block`, nothing is signed once the agreed Hive head is past that block.
    /// Returns the Hive transaction ID once a node reports this transaction included; the signed
    /// transaction is also handed to a second node. A "duplicate transaction" rejection from any
    /// node counts as success (an earlier node relayed it before failing). Every failure after
    /// signing returns [`BroadcastOutcomeUnknown`].
    pub async fn broadcast_ops_before(
        &self,
        operations: &[HiveOperation],
        key: &HivePrivateKey,
        max_head_block: Option<u64>,
    ) -> Result<String> {
        let dgp = self.get_dynamic_global_properties().await?;
        if let Some(max) = max_head_block.filter(|max| dgp.head_block_number > *max) {
            bail!(
                "Hive head {} is past block {max}, the latest this transaction may be signed at",
                dgp.head_block_number
            );
        }
        let ref_block_height = dgp.tapos_block_number.unwrap_or(dgp.head_block_number);
        let ref_block_id = dgp.tapos_block_id.as_deref().unwrap_or(&dgp.head_block_id);
        let head_id_bytes = hex::decode(ref_block_id.trim())
            .context("invalid head_block_id hex from Hive node")?;
        if head_id_bytes.len() < 8 {
            bail!("head_block_id shorter than 8 bytes");
        }
        let ref_block_num = (ref_block_height & 0xFFFF) as u16;
        let ref_block_prefix = u32::from_le_bytes([
            head_id_bytes[4],
            head_id_bytes[5],
            head_id_bytes[6],
            head_id_bytes[7],
        ]);
        let head_unix = parse_hive_utc_time(&dgp.time)?;
        let expiration_unix =
            u32::try_from(head_unix + TX_EXPIRATION_SECS).context("expiration overflows u32")?;
        let mut tx = Transaction::new(
            ref_block_num,
            ref_block_prefix,
            HiveTime::from_unix_timestamp(i64::from(expiration_unix))?,
        );
        for op in operations {
            tx.append_op(op.to_xylem()?);
        }
        tx.sign(key.wif(), HIVE_MAINNET_CHAIN_ID_HEX)?;

        // Everything from here on may have left this process: any failure is "outcome unknown".
        match self.xylem.broadcast_transaction_synchronous(&tx).await {
            Ok(receipt) => Ok(receipt.tx_id),
            Err(BroadcastError::OutcomeUnknown(msg)) => Err(BroadcastOutcomeUnknown(msg).into()),
            Err(BroadcastError::NotSent(e)) => {
                Err(anyhow!(e).context("transaction was not sent to any Hive node"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_test_wif(raw_key: [u8; 32]) -> String {
        let mut payload = Vec::with_capacity(33);
        payload.push(0x80);
        payload.extend_from_slice(&raw_key);
        let h1 = Sha256::digest(&payload);
        let h2 = Sha256::digest(h1);
        let mut full = payload;
        full.extend_from_slice(&h2[..4]);
        bs58::encode(full).into_string()
    }

    #[test]
    fn wif_roundtrip_and_checksum_validation() {
        let raw = [0x11u8; 32];
        let wif = make_test_wif(raw);
        let key = HivePrivateKey::from_wif(&wif).expect("valid WIF");
        assert!(key.hive_public_key().starts_with("STM"));
        // Surrounding whitespace is tolerated and gives the same key.
        let padded = HivePrivateKey::from_wif(&format!("  {wif}\n")).unwrap();
        assert_eq!(padded.hive_public_key(), key.hive_public_key());

        // Corrupt last char => checksum must fail
        let mut bad = wif.clone();
        bad.pop();
        bad.push(if wif.ends_with('A') { 'B' } else { 'A' });
        assert!(HivePrivateKey::from_wif(&bad).is_err());
        // An all-zero secret is not a valid secp256k1 key.
        assert!(HivePrivateKey::from_wif(&make_test_wif([0u8; 32])).is_err());
    }

    #[test]
    fn utc_time_roundtrip() {
        let ts = "2026-12-15T11:22:33";
        let unix = parse_hive_utc_time(ts).unwrap();
        assert_eq!(format_hive_utc_time(unix), ts);
        assert_eq!(format_hive_utc_time(unix + 60), "2026-12-15T11:23:33");
        assert_eq!(format_utc_date(unix), "2026-12-15");
    }

    #[test]
    fn transfer_and_custom_json_serialize_and_recover_pubkey() {
        let raw = [0x42u8; 32];
        let key = HivePrivateKey::from_wif(&make_test_wif(raw)).unwrap();

        let ops = vec![
            HiveOperation::Transfer {
                from: "alice".into(),
                to: "bob".into(),
                amount_hive_raw: 12_345, // 12.345 HIVE
                memo: "hivedex:fill_intent:7".into(),
            },
            HiveOperation::CustomJson {
                required_auths: vec!["alice".into()],
                required_posting_auths: vec![],
                id: "hivedex".into(),
                json: r#"{"op":"order.create"}"#.into(),
            },
        ];

        let tx_bytes = serialize_transaction(0x1234, 0xdeadbeef, 1_797_333_753, &ops).unwrap();
        assert_eq!(&tx_bytes[0..2], &0x1234u16.to_le_bytes());
        assert_eq!(&tx_bytes[2..6], &0xdeadbeefu32.to_le_bytes());
        assert_eq!(&tx_bytes[6..10], &1_797_333_753u32.to_le_bytes());
        assert_eq!(tx_bytes[10], 2); // 2 operations
        assert_eq!(tx_bytes[11], 2); // transfer op id = 2
        assert_eq!(*tx_bytes.last().unwrap(), 0); // extensions = []

        // Sign through the production path and check the signature recovers the exact key.
        let mut tx = Transaction::new(
            0x1234,
            0xdeadbeef,
            HiveTime::from_unix_timestamp(1_797_333_753).unwrap(),
        );
        for op in &ops {
            tx.append_op(op.to_xylem().unwrap());
        }
        assert_eq!(tx.to_bytes().unwrap(), tx_bytes);
        tx.sign(key.wif(), HIVE_MAINNET_CHAIN_ID_HEX).unwrap();
        let sig: [u8; 65] = hex::decode(&tx.signatures[0]).unwrap().try_into().unwrap();
        assert!(hive_xylem::crypto::is_canonical_signature(&sig));

        let mut h = Sha256::new();
        h.update(hex::decode(HIVE_MAINNET_CHAIN_ID_HEX).unwrap());
        h.update(&tx_bytes);
        let recovered =
            hive_xylem::recover_key_from_signature(&tx.signatures[0], &h.finalize()).unwrap();
        assert_eq!(recovered, key.hive_public_key());
    }

    #[test]
    fn keychain_buffer_sign_and_recover_stm_pubkey() {
        let key = HivePrivateKey::from_wif(&make_test_wif([0x77u8; 32])).unwrap();
        let expected_stm = key.hive_public_key();
        assert!(expected_stm.starts_with("STM"));

        let msg = "hivedex-mm:create_bid:alice:HONEYPOT:100000:5000:604800:1797333753000:abc123";
        let sig_hex = sign_hive_buffer(msg, &key).unwrap();
        let recovered = recover_hive_buffer_signer(msg, &sig_hex).unwrap();
        assert_eq!(recovered, expected_stm);

        // Tampered message must recover a different key
        let wrong = recover_hive_buffer_signer("tampered", &sig_hex).unwrap();
        assert_ne!(wrong, expected_stm);
    }

    fn dgp(head: u64, id: &str, time: &str) -> DynamicGlobalProperties {
        DynamicGlobalProperties {
            head_block_number: head,
            head_block_id: id.to_string(),
            time: time.to_string(),
            total_vesting_fund_hive: String::new(),
            total_vesting_shares: String::new(),
            tapos_block_number: None,
            tapos_block_id: None,
        }
    }

    fn dgp_with_vests(
        head: u64,
        id: &str,
        time: &str,
        fund: &str,
        shares: &str,
    ) -> DynamicGlobalProperties {
        DynamicGlobalProperties {
            total_vesting_fund_hive: fund.to_string(),
            total_vesting_shares: shares.to_string(),
            ..dgp(head, id, time)
        }
    }

    #[test]
    fn dgp_agreement_requires_matching_id_time_and_local_clock() {
        let now = parse_hive_utc_time("2026-12-18T12:00:00").unwrap();
        let a = dgp(100, "00000064aa", "2026-12-18T12:00:00");

        // Same head: identical id and time agree (id compare ignores case/whitespace).
        let same = dgp(100, " 00000064AA ", "2026-12-18T12:00:00");
        assert_eq!(agree_dgp(&a, &same, now).unwrap().head_block_number, 100);
        // Same head, different id or different time: no agreement.
        assert!(agree_dgp(&a, &dgp(100, "00000064bb", "2026-12-18T12:00:00"), now).is_none());
        assert!(agree_dgp(&a, &dgp(100, "00000064aa", "2026-12-18T12:00:03"), now).is_none());

        // Different heads: the higher one is returned when its time is consistent with the gap.
        let ahead = dgp(102, "00000066cc", "2026-12-18T12:00:06");
        assert_eq!(agree_dgp(&a, &ahead, now).unwrap().head_block_number, 102);
        assert_eq!(agree_dgp(&ahead, &a, now).unwrap().head_block_number, 102);
        // A time that does not fit the head gap is refused in either direction.
        assert!(agree_dgp(&a, &dgp(101, "00000065cc", "2026-12-18T13:00:03"), now).is_none());
        assert!(agree_dgp(&a, &dgp(101, "00000065cc", "2026-12-18T11:00:03"), now).is_none());
        // Head spread above 100 blocks is refused.
        assert!(agree_dgp(&a, &dgp(201, "000000c9cc", "2026-12-18T12:05:03"), now).is_none());
        assert!(agree_dgp(&a, &dgp(200, "000000c8cc", "2026-12-18T12:05:00"), now + 300).is_some());

        // An agreeing pair is still refused when chain time is far from the local clock.
        assert!(agree_dgp(&a, &same, now + MAX_DGP_CLOCK_SKEW_SECS).is_some());
        assert!(agree_dgp(&a, &same, now + MAX_DGP_CLOCK_SKEW_SECS + 1).is_none());
        assert!(agree_dgp(&a, &same, now - MAX_DGP_CLOCK_SKEW_SECS - 1).is_none());
        // Unparsable time never agrees and is never sane on its own.
        assert!(agree_dgp(&a, &dgp(100, "00000064aa", "soon"), now).is_none());
        assert!(dgp_time_sane(&a, now));
        assert!(!dgp_time_sane(&dgp(100, "00000064aa", "soon"), now));
        assert!(!dgp_time_sane(&a, now + 3_600));

        // Higher head with an earlier timestamp is refused (monotonicity).
        assert!(agree_dgp(&a, &dgp(102, "00000066cc", "2026-12-18T11:59:57"), now).is_none());
        // Head block id whose 4-byte prefix mismatches head_block_number is refused.
        assert!(agree_dgp(&a, &dgp(102, "00000064cc", "2026-12-18T12:00:06"), now).is_none());
        assert!(agree_dgp(&a, &dgp(102, "not-hex", "2026-12-18T12:00:06"), now).is_none());

        // Vesting ratio must agree within 1%, and the conservative lower ratio is kept.
        let v_lo = dgp_with_vests(
            100,
            "00000064aa",
            "2026-12-18T12:00:00",
            "100000.000 HIVE",
            "200000000.000000 VESTS",
        );
        let v_hi_ok = dgp_with_vests(
            101,
            "00000065bb",
            "2026-12-18T12:00:03",
            "100500.000 HIVE",
            "200000000.000000 VESTS",
        );
        let merged = agree_dgp(&v_lo, &v_hi_ok, now).unwrap();
        assert_eq!(merged.head_block_number, 101);
        assert_eq!(merged.total_vesting_fund_hive, "100000.000 HIVE");

        let v_inflated = dgp_with_vests(
            101,
            "00000065bb",
            "2026-12-18T12:00:03",
            "999999999.000 HIVE",
            "200000000.000000 VESTS",
        );
        assert!(agree_dgp(&v_lo, &v_inflated, now).is_none());
        // One side omitting vesting fields while the other includes them is refused.
        assert!(agree_dgp(&v_lo, &ahead, now).is_none());
    }

    #[test]
    fn broadcaster_dedups_and_enforces_https_urls() {
        let b = HiveBroadcaster::new(vec![
            "https://api.hive.blog/".into(),
            "HTTPS://api.hive.blog".into(),
            "https://api.deathwing.me".into(),
        ])
        .unwrap();
        assert_eq!(b.nodes.len(), 2);
        assert!(HiveBroadcaster::new(vec!["http://evil.example.com".into()]).is_err());
        assert!(HiveBroadcaster::new(vec!["http://127.0.0.1:8080".into()]).is_ok());
    }

    fn history_transfer(seq: u64, from: &str, to: &str, amount: &str, memo: &str, trx: &str) -> (u64, Value) {
        (
            seq,
            json!({
                "trx_id": trx,
                "op_in_trx": 0,
                "op": ["transfer", {"from": from, "to": to, "amount": amount, "memo": memo}],
            }),
        )
    }

    #[test]
    fn sent_transfer_lookup_matches_any_listed_memo_for_exact_counterparties() {
        let entries = vec![
            history_transfer(1, "mm", "bob", "1.000 HIVE", "hivedex:refund:fill:7:ev:42", "t1"),
            history_transfer(2, "mm", "carol", "1.000 HIVE", "hivedex:fill_intent:9", "t2"),
            (3, json!({"trx_id": "t3", "op": ["custom_json", {"id": "hivedex"}]})),
        ];
        let memos = ["hivedex:refund:fill:7:tx:abc:0", "hivedex:refund:fill:7:ev:42"];
        assert_eq!(sent_transfer_in_history(&entries, "mm", "bob", &memos), Some("t1".to_string()));
        // Wrong recipient, wrong sender or an unlisted memo never match.
        assert_eq!(sent_transfer_in_history(&entries, "mm", "carol", &memos), None);
        assert_eq!(sent_transfer_in_history(&entries, "bob", "bob", &memos), None);
        assert_eq!(sent_transfer_in_history(&entries, "mm", "bob", &["hivedex:fill_intent:9"]), None);
        assert_eq!(sent_transfer_in_history(&entries, "mm", "bob", &[]), None);
    }

    #[test]
    fn incoming_transfers_keep_only_entries_both_endpoints_report() {
        let both = history_transfer(5, "alice", "mm", "2.000 HIVE", "mm:fund:PIZZA", "t5");
        let both_diff_seq = history_transfer(3, "alice", "mm", "2.000 HIVE", "mm:fund:PIZZA", "t5");
        let only_first = history_transfer(6, "mm", "mm", "1000000.000 HIVE", "mm:fund:EVIL", "t6");
        let altered = history_transfer(5, "alice", "mm", "2000.000 HIVE", "mm:fund:PIZZA", "t5");

        let first = incoming_hive_transfers(&[both.clone(), only_first.clone()], "mm");
        assert_eq!(first.len(), 2);
        let agreed = keep_confirmed_transfers(first.clone(), &incoming_hive_transfers(std::slice::from_ref(&both), "mm"));
        assert_eq!(agreed.len(), 1);
        assert_eq!(agreed[0].tx_id, "t5");
        assert_eq!(agreed[0].amount_hive_raw, 2_000);
        // Differing node-local `seq` numbers across HAF/hived nodes still confirm when tx/amount/memo match.
        let agreed_diff_seq = keep_confirmed_transfers(
            first.clone(),
            &incoming_hive_transfers(std::slice::from_ref(&both_diff_seq), "mm"),
        );
        assert_eq!(agreed_diff_seq.len(), 1);
        assert_eq!(agreed_diff_seq[0].tx_id, "t5");
        // The same tx with a different amount on the second endpoint is not confirmed.
        assert!(keep_confirmed_transfers(first, &incoming_hive_transfers(&[altered], "mm")).is_empty());
    }

    fn history_at(seq: u64, time: &str, to: &str, memo: &str, trx: &str) -> (u64, Value) {
        (
            seq,
            json!({
                "trx_id": trx,
                "timestamp": time,
                "op": ["transfer", {"from": "mm", "to": to, "amount": "1.000 HIVE", "memo": memo}],
            }),
        )
    }

    #[test]
    fn history_reaches_back_only_with_an_entry_safely_older_than_the_marker() {
        let since = parse_hive_utc_time("2026-12-18T12:00:00").unwrap();
        let at = |seq, time| history_at(seq, time, "x", "m", "t");

        // Oldest entry older than the marker by more than the accepted clock gap.
        assert!(history_reaches_back(&[at(40, "2026-12-18T11:57:59"), at(41, "2026-12-18T12:05:00")], since));
        // Order of the entries does not matter: the lowest sequence number is the oldest.
        assert!(history_reaches_back(&[at(41, "2026-12-18T12:05:00"), at(40, "2026-12-18T11:57:59")], since));
        // The account's first operation is in the window: nothing older exists.
        assert!(history_reaches_back(&[at(0, "2026-12-18T12:03:00")], since));

        // Oldest entry inside the clock gap, at, or after the marker: the window may have missed it.
        assert!(!history_reaches_back(&[at(40, "2026-12-18T11:58:00"), at(41, "2026-12-18T12:05:00")], since));
        assert!(!history_reaches_back(&[at(40, "2026-12-18T12:00:00")], since));
        assert!(!history_reaches_back(&[at(40, "2026-12-18T12:04:00")], since));
        // No entries, or an oldest entry without a usable timestamp.
        assert!(!history_reaches_back(&[], since));
        assert!(!history_reaches_back(&[(40, json!({"op": ["transfer", {}]}))], since));
        assert!(!history_reaches_back(&[at(40, "yesterday")], since));
    }

    #[test]
    fn sent_transfer_is_absent_only_when_enough_complete_histories_all_lack_it() {
        let since = parse_hive_utc_time("2026-12-18T12:00:00").unwrap();
        let memo = "hivedex:fill_intent:9";
        let old = || history_at(40, "2026-12-18T11:00:00", "x", "other", "t0");
        let paid = || history_at(41, "2026-12-18T12:00:30", "bob", memo, "t1");
        let recent_only = || history_at(41, "2026-12-18T12:00:10", "x", "other", "t2");
        let verdict = |answers: &[Vec<(u64, Value)>], want: usize| {
            sent_transfer_verdict(answers, want, "mm", "bob", &[memo], since)
        };

        // Any history that shows the transfer settles it, whatever the others say.
        assert_eq!(verdict(&[vec![old()], vec![old(), paid()]], 2), SentTransfer::Found("t1".into()));
        assert_eq!(verdict(&[vec![paid()]], 2), SentTransfer::Found("t1".into()));
        assert_eq!(verdict(&[vec![paid()], vec![recent_only()]], 2), SentTransfer::Found("t1".into()));

        // Absent: the required number of histories, each reaching back past the marker, all lack it.
        assert_eq!(verdict(&[vec![old()], vec![old(), recent_only()]], 2), SentTransfer::Absent);
        assert_eq!(verdict(&[vec![old()]], 1), SentTransfer::Absent);

        // Too few histories, or one whose window starts after the marker: not known.
        assert_eq!(verdict(&[vec![old()]], 2), SentTransfer::Unknown);
        assert_eq!(verdict(&[vec![old()], vec![recent_only()]], 2), SentTransfer::Unknown);
        assert_eq!(verdict(&[vec![old()], vec![]], 2), SentTransfer::Unknown);
        assert_eq!(verdict(&[], 1), SentTransfer::Unknown);
        assert_eq!(verdict(&[], 0), SentTransfer::Unknown);
        // A transfer to someone else or with another memo is not this transfer.
        let elsewhere = history_at(41, "2026-12-18T12:00:30", "carol", memo, "t3");
        assert_eq!(verdict(&[vec![old(), elsewhere.clone()], vec![old(), elsewhere]], 2), SentTransfer::Absent);
    }

    #[test]
    fn node_counts_as_settled_only_with_a_current_head_past_the_settle_time() {
        let since = parse_hive_utc_time("2026-12-18T12:00:00").unwrap();
        let head_at = |secs_after: u64| dgp(100, "00000064aa", &format_hive_utc_time(since + secs_after));

        let settle = PENDING_SETTLE_SECS;
        assert!(node_settled(&head_at(settle), since, since + settle));
        assert!(node_settled(&head_at(settle + 30), since, since + settle));
        // Head time before the settle time, even when the local clock is past it.
        assert!(!node_settled(&head_at(settle - 1), since, since + settle + 60));
        // Head time far from the local clock in either direction.
        assert!(!node_settled(&head_at(settle), since, since + settle + MAX_DGP_CLOCK_SKEW_SECS + 1));
        assert!(!node_settled(&head_at(settle + 1_000), since, since + settle));
        // Unusable head time.
        assert!(!node_settled(&dgp(100, "00000064aa", "soon"), since, since + settle));
    }

    #[test]
    fn median_feed_needs_every_answer_valid_and_within_one_percent() {
        let feed = |base: &str, quote: &str| json!({ "base": base, "quote": quote });
        let one = [feed("0.250 HBD", "1.000 HIVE")];
        assert!((agreed_median_feed(&one).unwrap() - 0.25).abs() < 1e-12);

        // Two answers within 1%: the lower one is used.
        let close = [feed("0.250 HBD", "1.000 HIVE"), feed("0.252 HBD", "1.000 HIVE")];
        assert!((agreed_median_feed(&close).unwrap() - 0.25).abs() < 1e-12);
        let close_rev = [feed("0.252 HBD", "1.000 HIVE"), feed("0.250 HBD", "1.000 HIVE")];
        assert!((agreed_median_feed(&close_rev).unwrap() - 0.25).abs() < 1e-12);

        // More than 1% apart, or any answer unusable: no price.
        assert!(agreed_median_feed(&[feed("0.250 HBD", "1.000 HIVE"), feed("0.260 HBD", "1.000 HIVE")]).is_err());
        assert!(agreed_median_feed(&[feed("0.250 HBD", "1.000 HIVE"), feed("0.000 HBD", "1.000 HIVE")]).is_err());
        assert!(agreed_median_feed(&[feed("0.250 HBD", "1.000 HIVE"), feed("0.250 HBD", "0.000 HIVE")]).is_err());
        assert!(agreed_median_feed(&[feed("0.250 HBD", "1.000 HIVE"), json!({ "base": "0.250 HBD" })]).is_err());
        assert!(agreed_median_feed(&[]).is_err());
    }

    // ---- end-to-end broadcast through hive-xylem against a mock node ----

    /// One mock Hive node: serves a sane DGP and answers `broadcast_transaction_synchronous` with
    /// `confirm_id` (confirming that tx) or an HTTP 500. Records every signed tx it receives.
    async fn mock_node(
        confirm_id: Option<String>,
        now: u64,
    ) -> (String, std::sync::Arc<std::sync::Mutex<Vec<Value>>>) {
        use axum::{extract::State, routing::post, Json, Router};
        #[derive(Clone)]
        struct St {
            confirm_id: Option<String>,
            now: u64,
            seen: std::sync::Arc<std::sync::Mutex<Vec<Value>>>,
        }
        async fn handle(State(st): State<St>, Json(req): Json<Value>) -> (axum::http::StatusCode, Json<Value>) {
            let method = req["method"].as_str().unwrap_or("");
            let ok = |result: Value| {
                (axum::http::StatusCode::OK, Json(json!({"jsonrpc":"2.0","id":1,"result":result})))
            };
            if method == "condenser_api.get_dynamic_global_properties" {
                return ok(json!({
                    "head_block_number": 1000,
                    "head_block_id": format!("000003e8{}", "ab".repeat(16)),
                    "time": format_hive_utc_time(st.now),
                    "last_irreversible_block_num": 990,
                }));
            }
            if method == "condenser_api.broadcast_transaction_synchronous" {
                st.seen.lock().unwrap().push(req["params"][0].clone());
                return match &st.confirm_id {
                    Some(id) => ok(json!({"id": id, "block_num": 1001, "trx_num": 0, "expired": false})),
                    None => (axum::http::StatusCode::INTERNAL_SERVER_ERROR, Json(json!({}))),
                };
            }
            (axum::http::StatusCode::NOT_FOUND, Json(json!({})))
        }
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let app = Router::new()
            .route("/", post(handle))
            .with_state(St { confirm_id, now, seen: seen.clone() });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (url, seen)
    }

    fn e2e_ops() -> Vec<HiveOperation> {
        vec![HiveOperation::Transfer {
            from: "alice".into(),
            to: "bob".into(),
            amount_hive_raw: 1_500,
            memo: "e2e".into(),
        }]
    }

    #[tokio::test]
    async fn broadcast_ops_signs_canonically_and_returns_confirmed_tx_id() {
        let now = now_unix_secs();
        // The id depends only on the unsigned bytes, so the test can compute what the node confirms.
        let mut expect = Transaction::new(
            1000,
            u32::from_le_bytes([0xab; 4]),
            HiveTime::from_unix_timestamp((now + TX_EXPIRATION_SECS) as i64).unwrap(),
        );
        for op in e2e_ops() {
            expect.append_op(op.to_xylem().unwrap());
        }
        let want_id = expect.id().unwrap();

        let (url, seen) = mock_node(Some(want_id.clone()), now).await;
        let key = HivePrivateKey::from_wif(&make_test_wif([0x42u8; 32])).unwrap();
        let b = HiveBroadcaster::new(vec![url]).unwrap();
        let id = b.broadcast_ops(&e2e_ops(), &key).await.unwrap();
        assert_eq!(id, want_id);

        let seen = seen.lock().unwrap();
        let tx = &seen[0];
        assert_eq!(tx["ref_block_num"], 1000);
        assert_eq!(tx["operations"][0][0], "transfer");
        assert_eq!(tx["operations"][0][1]["amount"], "1.500 HIVE");
        let sig: [u8; 65] = hex::decode(tx["signatures"][0].as_str().unwrap()).unwrap().try_into().unwrap();
        assert!(hive_xylem::crypto::is_canonical_signature(&sig));
        let mut h = Sha256::new();
        h.update(hex::decode(HIVE_MAINNET_CHAIN_ID_HEX).unwrap());
        h.update(expect.to_bytes().unwrap());
        let signer = hive_xylem::recover_key_from_signature(tx["signatures"][0].as_str().unwrap(), &h.finalize()).unwrap();
        assert_eq!(signer, key.hive_public_key());
    }

    #[tokio::test]
    async fn broadcast_ops_failure_after_send_is_outcome_unknown() {
        let (url, seen) = mock_node(None, now_unix_secs()).await;
        let key = HivePrivateKey::from_wif(&make_test_wif([0x42u8; 32])).unwrap();
        let b = HiveBroadcaster::new(vec![url]).unwrap();
        let err = b.broadcast_ops(&e2e_ops(), &key).await.unwrap_err();
        assert!(err.downcast_ref::<BroadcastOutcomeUnknown>().is_some(), "{err:#}");
        assert_eq!(seen.lock().unwrap().len(), 1, "signed tx must have been sent");
    }

    #[tokio::test]
    async fn broadcast_ops_that_never_signs_is_not_outcome_unknown() {
        let (url, seen) = mock_node(None, now_unix_secs()).await;
        let key = HivePrivateKey::from_wif(&make_test_wif([0x42u8; 32])).unwrap();
        let b = HiveBroadcaster::new(vec![url]).unwrap();
        let bad = vec![HiveOperation::Transfer {
            from: "a".into(),
            to: "b".into(),
            amount_hive_raw: u128::MAX,
            memo: String::new(),
        }];
        let err = b.broadcast_ops(&bad, &key).await.unwrap_err();
        assert!(err.downcast_ref::<BroadcastOutcomeUnknown>().is_none());
        assert!(seen.lock().unwrap().is_empty(), "nothing may be sent");
    }

    // ---- multi-node read behaviour (characterization tests, written before the xylem move) ----

    type Script = Vec<(&'static str, Value)>;

    /// Mock Hive node answering each listed RPC method with a fixed result; any other method is a
    /// JSON-RPC error. `None` is a node that is down (HTTP 500 for everything).
    async fn script_node(script: Option<Script>) -> String {
        use axum::{extract::State, routing::post, Json, Router};
        use std::collections::HashMap;
        type St = std::sync::Arc<Option<HashMap<String, Value>>>;
        async fn handle(
            State(st): State<St>,
            Json(req): Json<Value>,
        ) -> (axum::http::StatusCode, Json<Value>) {
            let Some(map) = st.as_ref() else {
                return (axum::http::StatusCode::INTERNAL_SERVER_ERROR, Json(json!({})));
            };
            let method = req["method"].as_str().unwrap_or("");
            match map.get(method) {
                Some(r) => (
                    axum::http::StatusCode::OK,
                    Json(json!({"jsonrpc":"2.0","id":1,"result":r})),
                ),
                None => (
                    axum::http::StatusCode::OK,
                    Json(json!({"jsonrpc":"2.0","id":1,"error":{"code":-32601,"message":"no such method"}})),
                ),
            }
        }
        let state: St = std::sync::Arc::new(
            script.map(|v| v.into_iter().map(|(k, r)| (k.to_string(), r)).collect()),
        );
        let app = Router::new().route("/", post(handle)).with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        url
    }

    fn block_id(head: u64, tag: &str) -> String {
        format!("{head:08x}{}", tag.repeat(16 / tag.len()))
    }

    fn dgp_script(head: u64, tag: &str, time_unix: u64) -> Script {
        vec![(
            "condenser_api.get_dynamic_global_properties",
            json!({
                "head_block_number": head,
                "head_block_id": block_id(head, tag),
                "time": format_hive_utc_time(time_unix),
                "last_irreversible_block_num": head - 10,
            }),
        )]
    }

    async fn broadcaster(nodes: Vec<Option<Script>>) -> HiveBroadcaster {
        let mut urls = Vec::new();
        for n in nodes {
            urls.push(script_node(n).await);
        }
        HiveBroadcaster::new(urls).unwrap()
    }

    #[tokio::test]
    async fn two_node_dgp_with_equal_heads_is_accepted() {
        let now = now_unix_secs();
        let b = broadcaster(vec![Some(dgp_script(1000, "ab", now)), Some(dgp_script(1000, "ab", now))]).await;
        let dgp = b.get_dynamic_global_properties().await.unwrap();
        assert_eq!(dgp.head_block_number, 1000);
        assert_eq!(dgp.tapos_block_number, None);
    }

    #[tokio::test]
    async fn two_node_dgp_with_a_gap_pins_tapos_to_the_lower_head_the_higher_node_confirms() {
        let now = now_unix_secs();
        let lower = dgp_script(1000, "ab", now - 15);
        let mut higher = dgp_script(1005, "cd", now);
        // The higher node's header for block 1001 links back to the lower node's head id.
        higher.push((
            "condenser_api.get_block_header",
            json!({"previous": block_id(1000, "ab")}),
        ));
        let b = broadcaster(vec![Some(lower), Some(higher)]).await;
        let dgp = b.get_dynamic_global_properties().await.unwrap();
        assert_eq!(dgp.head_block_number, 1005);
        assert_eq!(dgp.tapos_block_number, Some(1000));
        assert_eq!(dgp.tapos_block_id.as_deref(), Some(block_id(1000, "ab").as_str()));
    }

    #[tokio::test]
    async fn two_node_dgp_is_rejected_when_the_higher_node_cannot_confirm_the_lower_head() {
        let now = now_unix_secs();
        let lower = dgp_script(1000, "ab", now - 15);
        let mut higher = dgp_script(1005, "cd", now);
        higher.push((
            "condenser_api.get_block_header",
            json!({"previous": block_id(1000, "ef")}), // a different chain
        ));
        let b = broadcaster(vec![Some(lower), Some(higher)]).await;
        let err = b.get_dynamic_global_properties().await.unwrap_err();
        assert!(format!("{err:#}").contains("quorum not reached"), "{err:#}");
    }

    #[tokio::test]
    async fn dgp_nodes_on_different_chains_do_not_agree_but_a_third_honest_node_breaks_the_tie() {
        let now = now_unix_secs();
        let liar = Some(dgp_script(1000, "ef", now));
        let honest = || Some(dgp_script(1000, "ab", now));
        let two = broadcaster(vec![liar.clone(), honest()]).await;
        assert!(two.get_dynamic_global_properties().await.is_err());
        let three = broadcaster(vec![liar, honest(), honest()]).await;
        let dgp = three.get_dynamic_global_properties().await.unwrap();
        assert_eq!(dgp.head_block_id, block_id(1000, "ab"));
    }

    fn accounts_script(hive: &str, hbd: &str, key: &str) -> Script {
        vec![(
            "condenser_api.get_accounts",
            json!([{
                "name": "alice",
                "balance": hive,
                "hbd_balance": hbd,
                "active": {"weight_threshold": 1, "key_auths": [[key, 1]]},
            }]),
        )]
    }

    #[tokio::test]
    async fn balances_take_the_lower_of_two_endpoints() {
        let b = broadcaster(vec![
            Some(accounts_script("10.000 HIVE", "5.000 HBD", "STMa")),
            Some(accounts_script("9.000 HIVE", "6.000 HBD", "STMa")),
        ])
        .await;
        assert_eq!(b.get_account_l1_balances("alice").await.unwrap(), (9_000, 5_000));
    }

    #[tokio::test]
    async fn balances_need_two_answers_when_two_endpoints_are_configured() {
        let one_down = broadcaster(vec![Some(accounts_script("10.000 HIVE", "5.000 HBD", "STMa")), None]).await;
        let err = one_down.get_account_l1_balances("alice").await.unwrap_err();
        assert!(format!("{err:#}").contains("fewer than 2"), "{err:#}");
        let single = broadcaster(vec![Some(accounts_script("10.000 HIVE", "5.000 HBD", "STMa"))]).await;
        assert_eq!(single.get_account_l1_balances("alice").await.unwrap(), (10_000, 5_000));
    }

    #[tokio::test]
    async fn a_down_first_node_is_skipped_for_the_next_one() {
        let b = broadcaster(vec![
            None,
            Some(accounts_script("10.000 HIVE", "5.000 HBD", "STMa")),
            Some(accounts_script("12.000 HIVE", "4.000 HBD", "STMa")),
        ])
        .await;
        assert_eq!(b.get_account_l1_balances("alice").await.unwrap(), (10_000, 4_000));
    }

    #[tokio::test]
    async fn authority_needs_two_agreeing_endpoints() {
        let k = |key| Some(accounts_script("1.000 HIVE", "0.000 HBD", key));
        let split = broadcaster(vec![k("STMa"), k("STMb")]).await;
        let err = split.get_account_authorized_pubkeys("alice").await.unwrap_err();
        assert!(format!("{err:#}").contains("quorum not reached"), "{err:#}");
        let tie_break = broadcaster(vec![k("STMa"), k("STMb"), k("STMb")]).await;
        assert_eq!(tie_break.get_account_authorized_pubkeys("alice").await.unwrap(), vec!["STMb".to_string()]);
        let single = broadcaster(vec![k("STMa")]).await;
        assert_eq!(single.get_account_authorized_pubkeys("alice").await.unwrap(), vec!["STMa".to_string()]);
    }

    #[tokio::test]
    async fn lowest_ask_takes_the_lower_of_two_endpoints() {
        let t = |ask: &str| Some(vec![("market_history_api.get_ticker", json!({"lowest_ask": ask}))]);
        let b = broadcaster(vec![t("0.300"), t("0.280")]).await;
        assert_eq!(b.get_l1_lowest_ask_hbd_per_hive().await.unwrap(), 0.28);
    }

    fn history_script(head_time: u64, entries: Value) -> Script {
        let mut s = dgp_script(2000, "ab", head_time);
        s.push(("condenser_api.get_account_history", entries));
        s
    }

    fn transfer_entry(seq: u64, to: &str, memo: &str, trx: &str) -> Value {
        json!([seq, {
            "trx_id": trx,
            "timestamp": "2020-01-01T00:00:00",
            "op": ["transfer", {"from": "alice", "to": to, "amount": "1.000 HIVE", "memo": memo}],
        }])
    }

    #[tokio::test]
    async fn settle_check_asks_only_nodes_whose_head_is_current_and_past_the_settle_time() {
        let now = now_unix_secs();
        let since = now - 1_000;
        let empty = || json!([[0, {"trx_id": "00", "timestamp": "2020-01-01T00:00:00", "op": ["vote", {}]}]]);
        // Stale head (500s old) is skipped; the two current nodes show full, empty-of-it history.
        let b = broadcaster(vec![
            Some(history_script(now - 500, empty())),
            Some(history_script(now, empty())),
            Some(history_script(now, empty())),
        ])
        .await;
        assert_eq!(b.sent_transfer_since("alice", "bob", &["m"], since).await, SentTransfer::Absent);

        // One current node is not enough when two are configured.
        let b = broadcaster(vec![
            Some(history_script(now - 500, empty())),
            Some(history_script(now, empty())),
        ])
        .await;
        assert_eq!(b.sent_transfer_since("alice", "bob", &["m"], since).await, SentTransfer::Unknown);

        // A transfer reported by either qualifying node is Found.
        let with = json!([[0, {"trx_id": "00", "timestamp": "2020-01-01T00:00:00", "op": ["vote", {}]}], transfer_entry(1, "bob", "m", "abc123")]);
        let b = broadcaster(vec![Some(history_script(now, empty())), Some(history_script(now, with))]).await;
        assert_eq!(
            b.sent_transfer_since("alice", "bob", &["m"], since).await,
            SentTransfer::Found("abc123".into())
        );
    }

    #[tokio::test]
    async fn sent_transfer_by_memo_is_found_when_either_endpoint_reports_it() {
        let h = |entries: Value| Some(vec![("condenser_api.get_account_history", entries)]);
        let b = broadcaster(vec![h(json!([])), h(json!([transfer_entry(5, "bob", "memo-1", "feed01")]))]).await;
        assert_eq!(
            b.find_sent_transfer_by_memo("alice", "bob", &["memo-1"], 100).await.unwrap(),
            Some("feed01".to_string())
        );
        let none = broadcaster(vec![h(json!([])), h(json!([]))]).await;
        assert_eq!(none.find_sent_transfer_by_memo("alice", "bob", &["memo-1"], 100).await.unwrap(), None);
    }
}
