use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use reqwest::Client;
use ripemd::Ripemd160;
use secp256k1::{
    ecdsa::{RecoverableSignature, RecoveryId},
    Message, PublicKey, Secp256k1, SecretKey,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// Hive Mainnet Chain ID (32 bytes):
/// `beeab0de00000000000000000000000000000000000000000000000000000000`
pub const HIVE_MAINNET_CHAIN_ID: [u8; 32] = [
    0xbe, 0xea, 0xb0, 0xde, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];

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
#[derive(Clone)]
pub struct HivePrivateKey {
    secret: SecretKey,
}

impl HivePrivateKey {
    /// Decode a standard Base58Check WIF private key (version byte `0x80`).
    pub fn from_wif(wif: &str) -> Result<Self> {
        let decoded = bs58::decode(wif.trim())
            .into_vec()
            .context("invalid base58 WIF private key")?;
        if decoded.len() != 37 && decoded.len() != 38 {
            bail!(
                "invalid WIF key length: expected 37 or 38 bytes, got {}",
                decoded.len()
            );
        }
        let split = decoded.len() - 4;
        let (payload, checksum) = decoded.split_at(split);
        let h1 = Sha256::digest(payload);
        let h2 = Sha256::digest(h1);
        if &h2[..4] != checksum {
            bail!("invalid WIF checksum");
        }
        if payload[0] != 0x80 {
            bail!("unexpected WIF version byte: 0x{:02x}", payload[0]);
        }
        let secret = SecretKey::from_slice(&payload[1..33]).context("invalid secp256k1 key")?;
        Ok(Self { secret })
    }

    pub fn secret_key(&self) -> &SecretKey {
        &self.secret
    }

    #[cfg(test)]
    pub fn hive_public_key(&self) -> String {
        let secp = Secp256k1::new();
        pubkey_to_hive_stm(&self.secret.public_key(&secp))
    }
}

/// Encode a compressed secp256k1 public key (33 bytes) into Hive's `STM...` Base58+RIPEMD160 format.
pub fn pubkey_to_hive_stm(pk: &PublicKey) -> String {
    let bytes = pk.serialize();
    let checksum = Ripemd160::digest(bytes);
    let mut full = Vec::with_capacity(37);
    full.extend_from_slice(&bytes);
    full.extend_from_slice(&checksum[..4]);
    format!("STM{}", bs58::encode(full).into_string())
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
    let rec_id_i32 = ((header - 27) & 3) as i32;
    let rec_id = RecoveryId::from_i32(rec_id_i32).context("invalid recovery id")?;
    let rec_sig = RecoverableSignature::from_compact(&raw[1..65], rec_id)
        .context("invalid compact secp256k1 signature")?;

    let digest: [u8; 32] = Sha256::digest(message.as_bytes()).into();
    let secp = Secp256k1::new();
    let pk = secp
        .recover_ecdsa(&Message::from_digest(digest), &rec_sig)
        .context("failed to recover public key from signature")?;
    Ok(pubkey_to_hive_stm(&pk))
}

/// Sign an arbitrary UTF-8 buffer identically to Hive Keychain `requestSignBuffer` (for tests/CLI).
#[cfg(test)]
pub fn sign_hive_buffer(message: &str, key: &HivePrivateKey) -> Result<String> {
    let digest: [u8; 32] = Sha256::digest(message.as_bytes()).into();
    let secp = Secp256k1::new();
    let msg = Message::from_digest(digest);
    for counter in 0u32..10_000 {
        let mut nd = Sha256::new();
        nd.update(digest);
        nd.update(counter.to_le_bytes());
        let nonce_data: [u8; 32] = nd.finalize().into();
        let rec_sig = secp.sign_ecdsa_recoverable_with_noncedata(&msg, key.secret_key(), &nonce_data);
        let (rec_id, compact) = rec_sig.serialize_compact();
        let mut sig65 = [0u8; 65];
        sig65[0] = 31u8 + (rec_id.to_i32() as u8);
        sig65[1..65].copy_from_slice(&compact);
        if is_canonical_hive_signature(&sig65) {
            return Ok(hex::encode(sig65));
        }
    }
    bail!("failed to produce canonical buffer signature")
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

/// Unsigned LEB128 varint encoding used by Graphene / Hive FC serialization.
fn write_varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let mut byte = (v & 0x7f) as u8;
        v >>= 7;
        if v != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if v == 0 {
            break;
        }
    }
}

fn write_string(out: &mut Vec<u8>, s: &str) {
    write_varint(out, s.len() as u64);
    out.extend_from_slice(s.as_bytes());
}

fn write_string_vec(out: &mut Vec<u8>, list: &[String]) {
    write_varint(out, list.len() as u64);
    for s in list {
        write_string(out, s);
    }
}

/// Serialize a legacy Hive Asset (`i64 amount` LE + `u8 precision` + 7-byte NUL-padded legacy symbol).
/// Note: Hive condenser legacy FC binary encoding ALWAYS uses `STEEM\0\0` for HIVE and `SBD\0\0\0\0` for HBD
/// (verified byte-for-byte against `condenser_api.get_transaction_hex` on Hive mainnet).
fn write_l1_asset(out: &mut Vec<u8>, amount_raw: u128, is_hbd: bool) -> Result<()> {
    let amt_i64 = i64::try_from(amount_raw).context("L1 amount overflows i64")?;
    out.extend_from_slice(&amt_i64.to_le_bytes());
    out.push(3u8);
    if is_hbd {
        out.extend_from_slice(b"SBD\0\0\0\0");
    } else {
        out.extend_from_slice(b"STEEM\0\0");
    }
    Ok(())
}

/// Serialize a single Hive operation to Graphene FC binary bytes.
pub fn serialize_operation(out: &mut Vec<u8>, op: &HiveOperation) -> Result<()> {
    match op {
        HiveOperation::Transfer {
            from,
            to,
            amount_hive_raw,
            memo,
        } => {
            write_varint(out, 2); // transfer op id = 2
            write_string(out, from);
            write_string(out, to);
            write_l1_asset(out, *amount_hive_raw, false)?;
            write_string(out, memo);
        }
        HiveOperation::CustomJson {
            required_auths,
            required_posting_auths,
            id,
            json,
        } => {
            write_varint(out, 18); // custom_json op id = 18
            write_string_vec(out, required_auths);
            write_string_vec(out, required_posting_auths);
            write_string(out, id);
            write_string(out, json);
        }
        HiveOperation::LimitOrderCreate {
            owner,
            orderid,
            amount_to_sell_raw,
            sell_is_hbd,
            min_to_receive_raw,
            receive_is_hbd,
            fill_or_kill,
            expiration_unix,
        } => {
            write_varint(out, 5); // limit_order_create op id = 5
            write_string(out, owner);
            out.extend_from_slice(&orderid.to_le_bytes());
            write_l1_asset(out, *amount_to_sell_raw, *sell_is_hbd)?;
            write_l1_asset(out, *min_to_receive_raw, *receive_is_hbd)?;
            out.push(if *fill_or_kill { 1u8 } else { 0u8 });
            out.extend_from_slice(&expiration_unix.to_le_bytes());
        }
    }
    Ok(())
}

/// Convert a `HiveOperation` into Hive condenser JSON tuple format: `["op_name", { ... }]`.
pub fn operation_to_json(op: &HiveOperation) -> Value {
    match op {
        HiveOperation::Transfer {
            from,
            to,
            amount_hive_raw,
            memo,
        } => json!([
            "transfer",
            {
                "from": from,
                "to": to,
                "amount": format_hive_l1(*amount_hive_raw),
                "memo": memo,
            }
        ]),
        HiveOperation::CustomJson {
            required_auths,
            required_posting_auths,
            id,
            json: payload,
        } => json!([
            "custom_json",
            {
                "required_auths": required_auths,
                "required_posting_auths": required_posting_auths,
                "id": id,
                "json": payload,
            }
        ]),
        HiveOperation::LimitOrderCreate {
            owner,
            orderid,
            amount_to_sell_raw,
            sell_is_hbd,
            min_to_receive_raw,
            receive_is_hbd,
            fill_or_kill,
            expiration_unix,
        } => json!([
            "limit_order_create",
            {
                "owner": owner,
                "orderid": orderid,
                "amount_to_sell": if *sell_is_hbd { format_hbd_l1(*amount_to_sell_raw) } else { format_hive_l1(*amount_to_sell_raw) },
                "min_to_receive": if *receive_is_hbd { format_hbd_l1(*min_to_receive_raw) } else { format_hive_l1(*min_to_receive_raw) },
                "fill_or_kill": fill_or_kill,
                "expiration": format_hive_utc_time(*expiration_unix as u64),
            }
        ]),
    }
}

/// Binary serialization of a Hive transaction body (excluding signatures).
pub fn serialize_transaction(
    ref_block_num: u16,
    ref_block_prefix: u32,
    expiration_unix: u32,
    operations: &[HiveOperation],
) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(128);
    out.extend_from_slice(&ref_block_num.to_le_bytes());
    out.extend_from_slice(&ref_block_prefix.to_le_bytes());
    out.extend_from_slice(&expiration_unix.to_le_bytes());
    write_varint(&mut out, operations.len() as u64);
    for op in operations {
        serialize_operation(&mut out, op)?;
    }
    write_varint(&mut out, 0); // extensions = []
    Ok(out)
}

/// Graphene/Hive canonical signature rule (enforced by all Hive witness nodes since HF20).
pub fn is_canonical_hive_signature(sig: &[u8; 65]) -> bool {
    (sig[1] & 0x80) == 0
        && !(sig[1] == 0 && (sig[2] & 0x80) == 0)
        && (sig[33] & 0x80) == 0
        && !(sig[33] == 0 && (sig[34] & 0x80) == 0)
}

/// Sign `SHA256(chain_id || tx_bytes)` with canonical secp256k1 recovery loop.
pub fn sign_tx_bytes(
    tx_bytes: &[u8],
    chain_id: &[u8; 32],
    key: &HivePrivateKey,
) -> Result<[u8; 65]> {
    let mut hasher = Sha256::new();
    hasher.update(chain_id);
    hasher.update(tx_bytes);
    let digest: [u8; 32] = hasher.finalize().into();

    let secp = Secp256k1::new();
    let msg = Message::from_digest(digest);

    for counter in 0u32..10_000 {
        let mut nd = Sha256::new();
        nd.update(digest);
        nd.update(counter.to_le_bytes());
        let nonce_data: [u8; 32] = nd.finalize().into();

        let rec_sig: RecoverableSignature =
            secp.sign_ecdsa_recoverable_with_noncedata(&msg, key.secret_key(), &nonce_data);
        let (rec_id, compact) = rec_sig.serialize_compact();

        let mut sig65 = [0u8; 65];
        sig65[0] = 31u8 + (rec_id.to_i32() as u8); // 27 + 4 (compressed) + recovery_id
        sig65[1..65].copy_from_slice(&compact);

        if is_canonical_hive_signature(&sig65) {
            return Ok(sig65);
        }
    }
    bail!("failed to find canonical Hive signature within 10000 attempts")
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

#[derive(Debug, Serialize)]
pub struct SignedHiveTransaction {
    pub ref_block_num: u16,
    pub ref_block_prefix: u32,
    pub expiration: String,
    pub operations: Vec<Value>,
    pub extensions: Vec<Value>,
    pub signatures: Vec<String>,
}

/// `broadcast_ops` error returned after the signed transaction was sent to at least one node without a
/// confirmed result (timeout, transport/HTTP error, RPC error). A node may still have relayed it, so callers
/// must account the spend as if it happened. Any other `broadcast_ops` error means nothing was sent.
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
#[derive(Debug, Clone)]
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

#[derive(Clone)]
pub struct HiveBroadcaster {
    client: Client,
    nodes: Vec<String>,
}

impl HiveBroadcaster {
    pub fn new(nodes: Vec<String>) -> Result<Self> {
        if nodes.is_empty() {
            bail!("at least one Hive API node URL is required");
        }
        let client = Client::builder()
            .timeout(Duration::from_secs(12))
            .user_agent("hivedex-mm/0.1")
            .build()?;
        Ok(Self { client, nodes })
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
        let env: RpcEnvelope<T> = resp
            .json()
            .await
            .map_err(|e| anyhow!("{node}: decode error: {e}"))?;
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

    /// Dynamic global properties confirmed by at least 2 agreeing Hive RPC endpoints (within 100
    /// blocks) when `>= 2` nodes are configured. Returns the higher head block of the agreeing
    /// pair so a single lagging/lying endpoint cannot trick expiry checks into paying expired ops.
    pub async fn get_dynamic_global_properties(&self) -> Result<DynamicGlobalProperties> {
        const MAX_HEAD_SPREAD: u64 = 100;
        if self.nodes.len() < 2 {
            return self
                .call("condenser_api.get_dynamic_global_properties", json!([]))
                .await;
        }
        let payload = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "condenser_api.get_dynamic_global_properties",
            "params": [],
        });
        let mut collected: Vec<DynamicGlobalProperties> = Vec::new();
        let mut last_err = anyhow!("no Hive RPC nodes available");
        for node in &self.nodes {
            match self.call_node::<DynamicGlobalProperties>(node, &payload).await {
                Ok(dgp) if dgp.head_block_number > 0 => {
                    if let Some(peer) = collected.iter().find(|prev| {
                        prev.head_block_number.abs_diff(dgp.head_block_number) <= MAX_HEAD_SPREAD
                    }) {
                        return Ok(if dgp.head_block_number >= peer.head_block_number {
                            dgp
                        } else {
                            peer.clone()
                        });
                    }
                    collected.push(dgp);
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

    /// Fetch live native L1 `(hive_raw, hbd_raw)` liquid balances for `account`.
    pub async fn get_account_l1_balances(&self, account: &str) -> Result<(u128, u128)> {
        let accounts: Vec<Value> = self
            .call("condenser_api.get_accounts", json!([[account]]))
            .await?;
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
        Ok((hive_raw, hbd_raw))
    }

    /// Fetch current Hive L1 Internal Market lowest Ask price (`HBD per 1 HIVE`).
    pub async fn get_l1_lowest_ask_hbd_per_hive(&self) -> Result<f64> {
        let ticker: Value = self
            .call("market_history_api.get_ticker", json!({}))
            .await?;
        let ask_str = ticker
            .get("lowest_ask")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow!("ticker missing lowest_ask"))?;
        let price: f64 = ask_str.parse().context("invalid lowest_ask")?;
        if !price.is_finite() || price <= 0.0 {
            bail!("non-positive lowest_ask: {ask_str}");
        }
        Ok(price)
    }

    /// Fetch Hive witness median price feed (`HBD per 1 HIVE`) for internal market sanity checks.
    pub async fn get_l1_median_feed_hbd_per_hive(&self) -> Result<f64> {
        let feed: Value = self
            .call("condenser_api.get_current_median_history_price", json!([]))
            .await?;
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
        Ok(price)
    }

    /// Check live Hive L1 account history for an already-sent transfer with exact `(from, to, memo)`.
    /// Prevents double-paying an intent even if the bot's local disk was wiped or restored.
    pub async fn find_sent_transfer_by_memo(
        &self,
        account: &str,
        to: &str,
        memo: &str,
        limit: u32,
    ) -> Result<Option<String>> {
        let entries: Vec<(u64, Value)> = self
            .call(
                "condenser_api.get_account_history",
                json!([account, -1, limit]),
            )
            .await?;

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
                && data.get("memo").and_then(|v| v.as_str()) == Some(memo)
            {
                let tx_id = entry
                    .get("trx_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("on-chain")
                    .to_string();
                return Ok(Some(tx_id));
            }
        }
        Ok(None)
    }

    /// Fetch recent incoming native L1 HIVE transfers to `account` (oldest first).
    pub async fn list_recent_incoming_hive_transfers(
        &self,
        account: &str,
        limit: u32,
    ) -> Result<Vec<IncomingHiveTransfer>> {
        let entries: Vec<(u64, Value)> = self
            .call(
                "condenser_api.get_account_history",
                json!([account, -1, limit]),
            )
            .await?;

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
                seq,
                tx_id,
                op_in_trx,
                from,
                amount_hive_raw,
                memo,
            });
        }
        Ok(out)
    }

    /// Build, sign, and synchronously broadcast a Hive L1 transaction containing `operations`.
    /// Returns the confirmed Hive transaction ID (`id`). A "duplicate transaction" rejection from any node
    /// counts as success (an earlier node relayed it before failing). Failures after the first send attempt
    /// return [`BroadcastOutcomeUnknown`].
    pub async fn broadcast_ops(
        &self,
        operations: &[HiveOperation],
        key: &HivePrivateKey,
    ) -> Result<String> {
        let dgp = self.get_dynamic_global_properties().await?;
        let head_id_bytes = hex::decode(dgp.head_block_id.trim())
            .context("invalid head_block_id hex from Hive node")?;
        if head_id_bytes.len() < 8 {
            bail!("head_block_id shorter than 8 bytes");
        }
        let ref_block_num = (dgp.head_block_number & 0xFFFF) as u16;
        let ref_block_prefix = u32::from_le_bytes([
            head_id_bytes[4],
            head_id_bytes[5],
            head_id_bytes[6],
            head_id_bytes[7],
        ]);
        let head_unix = parse_hive_utc_time(&dgp.time)?;
        let expiration_unix = u32::try_from(head_unix + 60).context("expiration overflows u32")?;
        let expiration_str = format_hive_utc_time(expiration_unix as u64);

        let tx_bytes =
            serialize_transaction(ref_block_num, ref_block_prefix, expiration_unix, operations)?;
        let sig65 = sign_tx_bytes(&tx_bytes, &HIVE_MAINNET_CHAIN_ID, key)?;

        let signed = SignedHiveTransaction {
            ref_block_num,
            ref_block_prefix,
            expiration: expiration_str,
            operations: operations.iter().map(operation_to_json).collect(),
            extensions: vec![],
            signatures: vec![hex::encode(sig65)],
        };

        // Hive tx id = first 20 bytes of SHA256(unsigned tx bytes).
        let local_tx_id = hex::encode(&Sha256::digest(&tx_bytes)[..20]);
        let payload = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "condenser_api.broadcast_transaction_synchronous",
            "params": [signed],
        });
        let mut last_err = String::from("no Hive RPC nodes available");
        let mut saw_ambiguous = false;
        let mut saw_rpc_rejection = false;
        for node in &self.nodes {
            match self.client.post(node).json(&payload).send().await {
                Ok(resp) if resp.status().is_success() => {
                    match resp.json::<RpcEnvelope<Value>>().await {
                        Ok(env) => {
                            if let Some(err) = env.error {
                                if err
                                    .to_string()
                                    .to_ascii_lowercase()
                                    .contains("duplicate transaction")
                                {
                                    // Already known to the network (e.g. relayed by a node that then timed out).
                                    return Ok(local_tx_id);
                                }
                                saw_rpc_rejection = true;
                                last_err = format!("{node} RPC error: {err}");
                            } else if let Some(resp) = env.result {
                                let tx_id = resp
                                    .get("id")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or(&local_tx_id);
                                return Ok(tx_id.to_string());
                            } else {
                                saw_ambiguous = true;
                                last_err = format!("{node}: empty RPC result");
                            }
                        }
                        Err(e) => {
                            saw_ambiguous = true;
                            last_err = format!("{node}: decode error: {e}");
                        }
                    }
                }
                Ok(resp) => {
                    saw_ambiguous = true;
                    last_err = format!("{node}: HTTP {}", resp.status());
                }
                Err(e) => {
                    saw_ambiguous = true;
                    last_err = format!("{node}: request error: {e}");
                }
            }
        }
        if saw_rpc_rejection && !saw_ambiguous {
            // Every contacted node returned an explicit blockchain rejection (e.g. RC, missing authority,
            // expired tapos) with zero transport ambiguity: the transaction was definitively not accepted.
            bail!("broadcast definitively rejected: {last_err}");
        }
        Err(BroadcastOutcomeUnknown(last_err).into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use secp256k1::ecdsa::RecoveryId;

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
        assert_eq!(key.secret_key().secret_bytes(), raw);

        // Corrupt last char => checksum must fail
        let mut bad = wif.clone();
        bad.pop();
        bad.push(if wif.ends_with('A') { 'B' } else { 'A' });
        assert!(HivePrivateKey::from_wif(&bad).is_err());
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

        let sig65 = sign_tx_bytes(&tx_bytes, &HIVE_MAINNET_CHAIN_ID, &key).unwrap();
        assert!(is_canonical_hive_signature(&sig65));

        // Verify signature recovers exact compressed public key
        let mut h = Sha256::new();
        h.update(HIVE_MAINNET_CHAIN_ID);
        h.update(&tx_bytes);
        let digest: [u8; 32] = h.finalize().into();

        let secp = Secp256k1::new();
        let rec_id = RecoveryId::from_i32((sig65[0] - 31) as i32).unwrap();
        let rec_sig = RecoverableSignature::from_compact(&sig65[1..65], rec_id).unwrap();
        let recovered = secp
            .recover_ecdsa(&Message::from_digest(digest), &rec_sig)
            .unwrap();
        let expected = key.secret_key().public_key(&secp);
        assert_eq!(recovered, expected);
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
}
