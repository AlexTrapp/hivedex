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
    use proptest::prelude::*;
    use ruint::aliases::U256;

    #[test]
    fn account_and_symbol_validation() {
        assert!(AccountName::parse("alice").is_ok());
        assert!(AccountName::parse("hive-swap-fees").is_ok());
        assert!(AccountName::parse("a.b").is_err());
        assert!(AccountName::parse("Alice").is_err());
        assert!(AccountName::parse("ab").is_err());
        assert!(AccountName::parse("0alice").is_err());
        assert!(AccountName::parse("bad--acct").is_err());

        assert!(Symbol::parse("WHIVE").is_ok());
        assert!(Symbol::parse("A1").is_ok());
        assert!(Symbol::parse("1A").is_err());
        assert!(Symbol::parse("a").is_err());
        assert!(Symbol::parse("TOOLONGSYMBOL").is_err());
        // Reserved native Hive L1 symbols must be blocked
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

        // Leading-zero numeric string rejected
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
                l1_amount: 5_000,
                fee_to: Some(AccountName::parse("hive-swap-fees").unwrap()),
            })
        );
        assert_eq!(
            parse_l1_memo("hivedex:fill:99"),
            Some(L1MemoAction::FillClaim { claim_id: 99 })
        );
        assert_eq!(
            parse_l1_memo("hivedex:withdraw:7"),
            Some(L1MemoAction::VaultWithdrawFulfilled { burn_id: 7 })
        );
    }

    #[test]
    fn custom_json_auth_rules() {
        let swap_json = r#"{"op":"pool.swap","route":["AAA:BBB:50"],"token_in":"AAA","amount_in":"10000","min_out":"1","max_block":100,"fee_to":"hive-swap-fees"}"#;
        let active_cj = CustomJsonOp {
            id: PROTOCOL_ID.into(),
            required_auths: vec!["alice".into()],
            required_posting_auths: vec![],
            json: swap_json.into(),
        };
        assert!(parse_custom_json(&active_cj).unwrap().is_some());

        // Posting auth must be rejected for swaps
        let posting_cj = CustomJsonOp {
            id: PROTOCOL_ID.into(),
            required_auths: vec![],
            required_posting_auths: vec!["alice".into()],
            json: swap_json.into(),
        };
        assert!(parse_custom_json(&posting_cj).is_err());

        // Heartbeat must use posting auth
        let hb_json = format!(
            r#"{{"op":"node.heartbeat","block":100,"state_root":"{}","rpc_url":"https://rpc.example.com"}}"#,
            "a".repeat(64)
        );
        let hb_ok = CustomJsonOp {
            id: PROTOCOL_ID.into(),
            required_auths: vec![],
            required_posting_auths: vec!["witness1".into()],
            json: hb_json.clone(),
        };
        assert!(parse_custom_json(&hb_ok).unwrap().is_some());
        let hb_active = CustomJsonOp {
            id: PROTOCOL_ID.into(),
            required_auths: vec!["witness1".into()],
            required_posting_auths: vec![],
            json: hb_json,
        };
        assert!(parse_custom_json(&hb_active).is_err());
    }

    #[test]
    fn swap_fee_split_referred_vs_unreferred() {
        // 50 bps pool: 100_000 in -> total_fee = 500
        let referred = compute_swap_hop(1_000_000, 1_000_000, 100_000, 50, true).unwrap();
        let unreferred = compute_swap_hop(1_000_000, 1_000_000, 100_000, 50, false).unwrap();

        // User gets identical output either way (zero "UI tax" penalty!)
        assert_eq!(referred.amount_out, unreferred.amount_out);
        assert_eq!(referred.total_fee, 500);
        assert_eq!(referred.referrer_fee, 250);
        assert_eq!(referred.lp_fee, 250);

        // Unreferred sends 100% of the fee (500) to LPs!
        assert_eq!(unreferred.referrer_fee, 0);
        assert_eq!(unreferred.lp_fee, 500);
        assert_eq!(unreferred.new_reserve_in, referred.new_reserve_in + 250);
    }

    proptest! {
        #[test]
        fn prop_swap_invariant_never_decreases(
            res_in in 1_000u128..1_000_000_000_000_000u128,
            res_out in 1_000u128..1_000_000_000_000_000u128,
            amt_in in 100u128..100_000_000_000_000u128,
            tier_idx in 0usize..3usize,
            referred in any::<bool>(),
        ) {
            let fee_bps = ALLOWED_FEE_TIERS[tier_idx];
            if let Ok(r) = compute_swap_hop(res_in, res_out, amt_in, fee_bps, referred) {
                let k_before = U256::from(res_in) * U256::from(res_out);
                let k_after = U256::from(r.new_reserve_in) * U256::from(r.new_reserve_out);
                prop_assert!(k_after >= k_before);
                prop_assert_eq!(r.referrer_fee + r.lp_fee, r.total_fee);
                prop_assert!(r.amount_out < res_out);
            }
        }

        #[test]
        fn prop_isqrt_exact(a in 1u128..u128::MAX, b in 1u128..u128::MAX) {
            let prod = U256::from(a) * U256::from(b);
            let s = isqrt_u256(prod);
            prop_assert!(s * s <= prod);
            let s1 = s + U256::from(1u8);
            prop_assert!(s1 * s1 > prod);
        }
    }
}
