use hivedex_protocol::*;
use serde_json::Value;

#[test]
fn ts_sdk_golden_ops_parse_cleanly_in_rust() {
    let raw = include_str!("ts_golden.json");
    let ops: Vec<Value> = serde_json::from_str(raw).expect("valid golden json array");
    assert!(ops.len() >= 15);

    for (idx, item) in ops.iter().enumerate() {
        let arr = item.as_array().expect("tuple");
        let kind = arr[0].as_str().expect("op kind");
        let body = &arr[1];
        match kind {
            "custom_json" => {
                let cj = CustomJsonOp {
                    id: body["id"].as_str().unwrap().to_string(),
                    required_auths: body["required_auths"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|s| s.as_str().unwrap().to_string())
                        .collect(),
                    required_posting_auths: body["required_posting_auths"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|s| s.as_str().unwrap().to_string())
                        .collect(),
                    json: body["json"].as_str().unwrap().to_string(),
                };
                let parsed = parse_custom_json(&cj)
                    .unwrap_or_else(|e| panic!("golden op #{idx} failed parse_custom_json: {e}"));
                assert!(parsed.is_some(), "golden op #{idx} ignored");
            }
            "transfer" => {
                let amount = body["amount"].as_str().unwrap();
                let memo = body["memo"].as_str().unwrap();
                parse_hive_l1_amount(amount)
                    .unwrap_or_else(|e| panic!("golden op #{idx} failed amount parse: {e}"));
                assert!(
                    parse_l1_memo(memo).is_some(),
                    "golden op #{idx} memo not recognized: {memo}"
                );
            }
            other => panic!("unexpected op kind {other}"),
        }
    }
}
