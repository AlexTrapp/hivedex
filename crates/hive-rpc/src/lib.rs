//! Resilient multi-node Hive L1 JSON-RPC client supporting both `block_api` (HF26/NAI)
//! and `condenser_api` encodings, with strict block integrity and response-size checks.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use hivedex_protocol::{
    parse_hive_l1_amount, parse_hive_vests_amount, CustomJsonOp, HiveBlock, HiveOperation,
    HiveTransaction, L1Asset, L1DelegateVestsOp, L1LimitOrderCancelOp, L1LimitOrderCreateOp,
    L1TransferOp,
};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use thiserror::Error;
use tracing::{debug, warn};

/// Hard cap on any single Hive JSON-RPC HTTP response body (32 MiB) to prevent OOM DoS.
pub const MAX_RPC_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

pub const DEFAULT_HIVE_NODES: &[&str] = &[
    "https://api.hive.blog",
    "https://api.deathwing.me",
    "https://api.openhive.network",
    "https://rpc.mahdiyari.info",
    "https://hive-api.arcange.eu",
    "https://api.syncad.com",
    "https://techcoderx.com",
    "https://hived.emre.sh",
];

#[derive(Debug, Error)]
pub enum HiveRpcError {
    #[error("all hive rpc nodes failed: {0}")]
    AllNodesFailed(String),
    #[error("decode error: {0}")]
    Decode(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DynamicGlobalProperties {
    pub head_block_number: u64,
    pub last_irreversible_block_num: u64,
    pub time: String,
}

pub struct HiveRpcClient {
    http: Client,
    nodes: Vec<String>,
    cursor: AtomicUsize,
}

impl HiveRpcClient {
    pub fn new(nodes: Vec<String>) -> Self {
        let nodes = if nodes.is_empty() {
            DEFAULT_HIVE_NODES.iter().map(|s| (*s).to_string()).collect()
        } else {
            nodes
        };
        let http = Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(15))
            .user_agent("hivedexd/0.1")
            .build()
            .expect("reqwest client");
        Self {
            http,
            nodes,
            cursor: AtomicUsize::new(0),
        }
    }

    async fn read_capped_json(&self, mut resp: reqwest::Response) -> Result<Value, String> {
        if let Some(len) = resp.content_length() {
            if len as usize > MAX_RPC_RESPONSE_BYTES {
                return Err(format!("response content-length {len} exceeds 32 MiB cap"));
            }
        }
        let mut buf = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|e| format!("body read error: {e}"))? {
            if buf.len().saturating_add(chunk.len()) > MAX_RPC_RESPONSE_BYTES {
                return Err("response body exceeded 32 MiB cap".into());
            }
            buf.extend_from_slice(&chunk);
        }
        serde_json::from_slice::<Value>(&buf).map_err(|e| format!("json decode error: {e}"))
    }

    /// Execute a JSON-RPC call and run a caller-provided validator/decoder *inside* the
    /// failover loop so malformed, empty, or lagging RPC nodes automatically rotate.
    async fn call_and_decode<T, F>(
        &self,
        method: &str,
        params: Value,
        decode: F,
    ) -> Result<T, HiveRpcError>
    where
        F: Fn(Value) -> Result<T, HiveRpcError>,
    {
        let payload = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params,
        });
        let n = self.nodes.len();
        let start = self.cursor.load(Ordering::Relaxed) % n;
        let mut last_err = String::new();

        for offset in 0..n {
            let idx = (start + offset) % n;
            let url = &self.nodes[idx];
            match self.http.post(url).json(&payload).send().await {
                Ok(resp) if resp.status().is_success() => match self.read_capped_json(resp).await {
                    Ok(body) => {
                        if let Some(err) = body.get("error").filter(|e| !e.is_null()) {
                            last_err = format!("{url}: rpc error {err}");
                            warn!(url, method, %err, "hive rpc returned error, rotating");
                            continue;
                        }
                        let Some(result) = body.get("result") else {
                            last_err = format!("{url}: missing result field");
                            warn!(url, method, "hive rpc missing result field, rotating");
                            continue;
                        };
                        match decode(result.clone()) {
                            Ok(val) => {
                                if offset > 0 {
                                    self.cursor.store(idx, Ordering::Relaxed);
                                }
                                return Ok(val);
                            }
                            Err(e) => {
                                last_err = format!("{url}: {e}");
                                warn!(url, method, error = %e, "hive rpc returned invalid/malformed payload, rotating");
                            }
                        }
                    }
                    Err(e) => {
                        last_err = format!("{url}: {e}");
                        warn!(url, method, error = %e, "hive rpc body/json error, rotating");
                    }
                },
                Ok(resp) => {
                    last_err = format!("{url}: HTTP {}", resp.status());
                    warn!(url, method, status = %resp.status(), "hive rpc HTTP error, rotating");
                }
                Err(e) => {
                    last_err = format!("{url}: transport error {e}");
                    warn!(url, method, error = %e, "hive rpc transport error, rotating");
                }
            }
        }
        Err(HiveRpcError::AllNodesFailed(last_err))
    }

    pub async fn get_dynamic_global_properties(
        &self,
    ) -> Result<DynamicGlobalProperties, HiveRpcError> {
        self.call_and_decode(
            "condenser_api.get_dynamic_global_properties",
            json!([]),
            |val| {
                let dgp: DynamicGlobalProperties = serde_json::from_value(val)
                    .map_err(|e| HiveRpcError::Decode(e.to_string()))?;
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
        )
        .await
    }

    /// Fetch `[starting_block_num .. starting_block_num + count)` via `block_api.get_block_range`.
    /// Validates block_id prefix, required header fields, and intra-batch `previous` hash links.
    pub async fn get_block_range(
        &self,
        starting_block_num: u64,
        count: u32,
    ) -> Result<Vec<HiveBlock>, HiveRpcError> {
        let count = count.clamp(1, 1_000);
        let blocks = self
            .call_and_decode(
                "block_api.get_block_range",
                json!({
                    "starting_block_num": starting_block_num,
                    "count": count,
                }),
                |val| {
                    let raw_blocks = val
                        .get("blocks")
                        .and_then(|b| b.as_array())
                        .ok_or_else(|| HiveRpcError::Decode("missing blocks array".into()))?;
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
                    for (i, b) in raw_blocks.iter().enumerate() {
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
                },
            )
            .await?;

        debug!(starting_block_num, count = blocks.len(), "fetched hive block range");
        Ok(blocks)
    }
}

fn is_valid_hive_block_hash(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn decode_block(block_num: u64, v: &Value) -> Result<HiveBlock, HiveRpcError> {
    let block_id = v
        .get("block_id")
        .and_then(|x| x.as_str())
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
        .get("previous")
        .and_then(|x| x.as_str())
        .filter(|s| is_valid_hive_block_hash(s))
        .ok_or_else(|| HiveRpcError::Decode(format!("invalid or missing previous at {block_num}")))?
        .to_ascii_lowercase();

    let timestamp = v
        .get("timestamp")
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| HiveRpcError::Decode(format!("missing timestamp at {block_num}")))?
        .to_string();

    let witness = v
        .get("witness")
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| HiveRpcError::Decode(format!("missing witness at {block_num}")))?
        .to_string();

    let raw_txs = v
        .get("transactions")
        .and_then(|x| x.as_array())
        .ok_or_else(|| HiveRpcError::Decode(format!("missing transactions array at {block_num}")))?;
    let tx_ids = v.get("transaction_ids").and_then(|x| x.as_array());

    let mut transactions = Vec::with_capacity(raw_txs.len());
    for (idx, tx) in raw_txs.iter().enumerate() {
        let tx_id = tx_ids
            .and_then(|ids| ids.get(idx))
            .and_then(|x| x.as_str())
            .or_else(|| tx.get("transaction_id").and_then(|x| x.as_str()))
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("{block_num}:{idx}"));

        let mut operations = Vec::new();
        if let Some(ops) = tx.get("operations").and_then(|x| x.as_array()) {
            for op in ops {
                operations.push(decode_operation(op));
            }
        }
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

    #[test]
    fn decode_hf26_and_legacy_ops() {
        let block = json!({
            "block_id": mk_id(90_000_000),
            "previous": mk_id(89_999_999),
            "timestamp": "2026-12-14T18:00:00",
            "witness": "blocktrades",
            "transaction_ids": ["tx_a", "tx_b"],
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

        let decoded = decode_block(90_000_000, &block).unwrap();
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
        assert!(decode_block(90_000_000, &json!({})).is_err());
        // Wrong block_id prefix (90_000_001 instead of 90_000_000)
        let bad_prefix = json!({
            "block_id": mk_id(90_000_001),
            "previous": mk_id(89_999_999),
            "timestamp": "2026-12-14T18:00:00",
            "witness": "blocktrades",
            "transactions": []
        });
        assert!(decode_block(90_000_000, &bad_prefix).is_err());
        // Missing transactions array
        let no_txs = json!({
            "block_id": mk_id(90_000_000),
            "previous": mk_id(89_999_999),
            "timestamp": "2026-12-14T18:00:00",
            "witness": "blocktrades"
        });
        assert!(decode_block(90_000_000, &no_txs).is_err());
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
