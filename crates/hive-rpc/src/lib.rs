//! Resilient multi-node Hive L1 JSON-RPC client supporting both `block_api` (HF26/NAI)
//! and `condenser_api` encodings.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use hivedex_protocol::{
    parse_hive_l1_amount, CustomJsonOp, HiveBlock, HiveOperation, HiveTransaction, L1Asset,
    L1TransferOp,
};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use thiserror::Error;
use tracing::{debug, warn};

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

    async fn call(&self, method: &str, params: Value) -> Result<Value, HiveRpcError> {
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
                Ok(resp) if resp.status().is_success() => match resp.json::<Value>().await {
                    Ok(body) => {
                        if let Some(err) = body.get("error") {
                            last_err = format!("{url}: rpc error {err}");
                            warn!(url, method, %err, "hive rpc returned error, rotating");
                            continue;
                        }
                        if let Some(result) = body.get("result") {
                            if offset > 0 {
                                self.cursor.store(idx, Ordering::Relaxed);
                            }
                            return Ok(result.clone());
                        }
                        last_err = format!("{url}: missing result field");
                    }
                    Err(e) => {
                        last_err = format!("{url}: json decode error {e}");
                        warn!(url, method, error = %e, "hive rpc decode error, rotating");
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
        let val = self
            .call("condenser_api.get_dynamic_global_properties", json!([]))
            .await?;
        serde_json::from_value(val).map_err(|e| HiveRpcError::Decode(e.to_string()))
    }

    /// Fetch `[starting_block_num .. starting_block_num + count)` via `block_api.get_block_range`.
    pub async fn get_block_range(
        &self,
        starting_block_num: u64,
        count: u32,
    ) -> Result<Vec<HiveBlock>, HiveRpcError> {
        let count = count.clamp(1, 1_000);
        let val = self
            .call(
                "block_api.get_block_range",
                json!({
                    "starting_block_num": starting_block_num,
                    "count": count,
                }),
            )
            .await?;
        let raw_blocks = val
            .get("blocks")
            .and_then(|b| b.as_array())
            .ok_or_else(|| HiveRpcError::Decode("missing blocks array".into()))?;

        let mut out = Vec::with_capacity(raw_blocks.len());
        for (i, b) in raw_blocks.iter().enumerate() {
            let block_num = starting_block_num + i as u64;
            out.push(decode_block(block_num, b)?);
        }
        debug!(starting_block_num, count = out.len(), "fetched hive block range");
        Ok(out)
    }
}

pub fn decode_block(block_num: u64, v: &Value) -> Result<HiveBlock, HiveRpcError> {
    let block_id = v
        .get("block_id")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let timestamp = v
        .get("timestamp")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let witness = v
        .get("witness")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();

    let tx_ids = v.get("transaction_ids").and_then(|x| x.as_array());
    let raw_txs = v.get("transactions").and_then(|x| x.as_array());

    let mut transactions = Vec::new();
    if let Some(txs) = raw_txs {
        for (idx, tx) in txs.iter().enumerate() {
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
    }

    Ok(HiveBlock {
        block_num,
        block_id,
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

    #[test]
    fn decode_hf26_and_legacy_ops() {
        let block = json!({
            "block_id": "00000001abcd",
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
                                "amount": { "amount": "50000", "precision": 3, "nai": "@@000000021" },
                                "memo": "hivedex:reserve:PIZZA"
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
        assert_eq!(decoded.transactions.len(), 2);
        match &decoded.transactions[0].operations[0] {
            HiveOperation::Transfer(t) => {
                assert_eq!(t.amount_raw, 50_000);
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
        assert!(!blocks[0].block_id.is_empty());
    }
}
