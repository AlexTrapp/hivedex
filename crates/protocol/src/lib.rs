pub mod constants;
pub mod math;
pub mod ops;
pub mod types;

pub use constants::*;
pub use math::*;
pub use ops::*;
pub use types::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_and_symbol_validation() {
        assert!(AccountName::parse("alice").is_ok());
        assert!(AccountName::parse("hive-swap-fees").is_ok());
        assert!(AccountName::parse("hive-swap.com").is_ok());
        assert!(AccountName::parse("a.b").is_err());
        assert!(AccountName::parse("Alice").is_err());
        assert!(AccountName::parse("ab").is_err());
        assert!(AccountName::parse("0alice").is_err());
        assert!(AccountName::parse("bad--acct").is_err());

        assert!(Symbol::parse("JIMMY").is_ok());
        assert!(Symbol::parse("A1").is_ok());
        assert!(Symbol::parse("1A").is_err());
        assert!(Symbol::parse("a").is_err());
        assert!(Symbol::parse("TOOLONGSYMBOL").is_err());
        assert!(Symbol::parse("HIVE").is_err());
        assert!(Symbol::parse("HBD").is_err());
        assert!(Symbol::parse("VESTS").is_err());
        assert!(Symbol::parse("HP").is_err());
    }

    #[test]
    fn metadata_xss_and_canonical_u128_validation() {
        let good = TokenMetadata {
            name: "Pizza Token".into(),
            icon_url: "ipfs://QmExampleHash123".into(),
            website: "https://hive.pizza".into(),
            description: "Community gaming token".into(),
            metadata_uri: "ipfs://QmMetadataJson".into(),
        };
        assert!(good.validate().is_ok());

        let xss_website = TokenMetadata {
            website: "javascript:alert(1)".into(),
            ..good.clone()
        };
        assert!(xss_website.validate().is_err());

        let xss_icon = TokenMetadata {
            icon_url: "data:text/html,<script>alert(1)</script>".into(),
            ..good.clone()
        };
        assert!(xss_icon.validate().is_err());

        let bidi_name = TokenMetadata {
            name: "PIZZA\u{202E}EVIL".into(),
            ..good.clone()
        };
        assert!(bidi_name.validate().is_err());

        let bad_leading_zero = CustomJsonOp {
            id: PROTOCOL_ID.into(),
            required_auths: vec!["alice".into()],
            required_posting_auths: vec![],
            json: r#"{"op":"token.stake","symbol":"PIZZA","amount":"000100"}"#.into(),
        };
        assert!(parse_custom_json(&bad_leading_zero).is_err());
    }

    #[test]
    fn parse_l1_amounts_and_memos() {
        assert_eq!(parse_hive_l1_amount("50.000 HIVE").unwrap(), (50_000, L1Asset::Hive));
        assert_eq!(parse_hive_l1_amount("0.001 HBD").unwrap(), (1, L1Asset::Hbd));
        assert!(parse_hive_l1_amount("50.00 HIVE").is_err());
        assert!(parse_hive_l1_amount("10.000 BTC").is_err());

        assert_eq!(
            parse_l1_memo("hivedex:reserve:PIZZA"),
            Some(L1MemoAction::ReserveSymbol {
                symbol: Symbol::parse("PIZZA").unwrap()
            })
        );
        assert_eq!(
            parse_l1_memo("hivedex:claim:42:5000:hive-swap-fees"),
            Some(L1MemoAction::ClaimOrder {
                order_id: 42,
                hive_amount: 5_000,
                fee_to: Some(AccountName::parse("hive-swap-fees").unwrap()),
            })
        );
        assert_eq!(
            parse_l1_memo("hivedex:fill:99"),
            Some(L1MemoAction::FillClaim { claim_id: 99 })
        );
        assert_eq!(
            parse_l1_memo("hivedex:fill_intent:7"),
            Some(L1MemoAction::FillIntent { intent_id: 7 })
        );
    }

    #[test]
    fn custom_json_auth_rules() {
        let intent_json = r#"{"op":"intent.sell","token":"PIZZA","sell_amount":"10000","min_hive":"5000","solver":"bot-mm","expiry_block":120,"fee_to":"hive-swap-fees"}"#;
        let active_cj = CustomJsonOp {
            id: PROTOCOL_ID.into(),
            required_auths: vec!["alice".into()],
            required_posting_auths: vec![],
            json: intent_json.into(),
        };
        assert!(parse_custom_json(&active_cj).unwrap().is_some());

        // Posting auth must be rejected for financial ops
        let posting_cj = CustomJsonOp {
            id: PROTOCOL_ID.into(),
            required_auths: vec![],
            required_posting_auths: vec!["alice".into()],
            json: intent_json.into(),
        };
        assert!(parse_custom_json(&posting_cj).is_err());

        // Posting auth IS allowed for directory ops (`node.announce` & `solver.announce`)
        let solver_cj = CustomJsonOp {
            id: PROTOCOL_ID.into(),
            required_auths: vec![],
            required_posting_auths: vec!["bot-mm".into()],
            json: r#"{"op":"solver.announce","url":"https://mm.example.com/","tokens":["PIZZA"],"label":"Pizza MM","spread_bps":100}"#.into(),
        };
        let parsed = parse_custom_json(&solver_cj).unwrap().unwrap();
        assert_eq!(parsed.sender.as_str(), "bot-mm");
        match parsed.op {
            ProtocolOp::SolverAnnounce { url, tokens, .. } => {
                assert_eq!(url, "https://mm.example.com");
                assert_eq!(tokens.len(), 1);
            }
            _ => panic!("expected SolverAnnounce"),
        }
    }

    #[test]
    fn order_math_and_claim_burn_bounds() {
        assert_eq!(required_claim_burn(1_000).unwrap(), 10); // 1.000 HIVE -> 0.010 min
        assert_eq!(required_claim_burn(50_000).unwrap(), 50); // 50.000 HIVE -> 0.050 (0.10%)
        assert_eq!(compute_order_token_amount(5_000, 100_000, 10_000).unwrap(), 50_000);
    }

    #[test]
    fn fair_launch_curve_rungs_deterministic_and_zero_dust() {
        let supply = 21_000_000u128 * 100_000_000u128 + 7; // non-divisible by 20 to verify remainder handling
        let convex = FairLaunchConfig {
            rungs: 20,
            first_rung_hive: 25_000,
            last_rung_hive: 250_000,
            curve_shape: CurveShape::Convex,
        };
        let rungs = compute_fair_launch_rungs(supply, &convex).unwrap();
        assert_eq!(rungs.len(), 20);
        assert_eq!(rungs.iter().map(|(t, _)| *t).sum::<u128>(), supply);
        assert_eq!(rungs[0].1, 25_000);
        assert_eq!(rungs[19].1, 250_000);
        for w in rungs.windows(2) {
            assert!(w[1].1 >= w[0].1);
        }

        let linear = FairLaunchConfig {
            rungs: 10,
            first_rung_hive: 10_000,
            last_rung_hive: 100_000,
            curve_shape: CurveShape::Linear,
        };
        let lin_rungs = compute_fair_launch_rungs(1_000_000, &linear).unwrap();
        assert_eq!(lin_rungs.len(), 10);
        assert_eq!(lin_rungs[0].1, 10_000);
        assert_eq!(lin_rungs[9].1, 100_000);
        assert_eq!(lin_rungs.iter().map(|(_, h)| *h).sum::<u128>(), 550_000);

        // Bounds validation
        let bad_rungs = FairLaunchConfig { rungs: 4, ..convex.clone() };
        assert!(compute_fair_launch_rungs(supply, &bad_rungs).is_err());
        let bad_mult = FairLaunchConfig {
            rungs: 10,
            first_rung_hive: 1_000,
            last_rung_hive: 1_000_001,
            curve_shape: CurveShape::Convex,
        };
        assert!(compute_fair_launch_rungs(supply, &bad_mult).is_err());
    }
}
