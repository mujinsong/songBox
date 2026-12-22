use serde_json::json;
use songbox_core::{
    instrument_mutable_globals, schema_to_mbti, CodeModeEngine, PoolConfig, SandboxPool,
    SkillPackage, ToolContract,
};
use std::path::PathBuf;

fn finrisk_wasm_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../moonbit/guest-sdk/target/wasm/release/build/finrisk_env/finrisk_env.wasm")
}

fn temp_cache_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("songbox-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

#[test]
fn test_mutable_global_instrumentation_exports_all() {
    let bytes = std::fs::read(finrisk_wasm_path()).expect("read finrisk_env.wasm");
    let (instrumented, names) =
        instrument_mutable_globals(&bytes).expect("instrument mutable globals");
    assert!(
        !names.is_empty(),
        "MoonBit --target wasm must expose at least one mutable global (stack/heap ptr)"
    );
    assert!(instrumented.len() >= bytes.len());
}

#[test]
fn test_end_to_end_pool_fork_verifier_and_cow() {
    let cache_dir = temp_cache_dir("e2e");
    let mut cfg = PoolConfig::new(finrisk_wasm_path());
    cfg.cache_dir = cache_dir.clone();
    cfg.num_workers = 4;
    let pool = SandboxPool::new(cfg).expect("create pool");
    pool.register_http_stub(
        "/risk/detail",
        r#"{"tier":"gold","account_id":"ACC-1001"}"#,
        r#"{"risk_tier":"low","note":"false_positive"}"#,
    );

    let envs = pool.create_envs(2, 100, "{}").expect("create envs");
    let e0 = envs[0];
    let out = pool
        .step_transactional(
            e0,
            r#"{"action":"verify_kyc","args":{"user_id":"USR-1001","kyc_pin":"4829"}}"#,
            None,
            None,
        )
        .unwrap();
    assert_eq!(out.status, 0);

    // Fork at decision point after KYC.
    let snap = pool.snapshot(e0).unwrap();
    let bad_branch = pool.fork(snap, Some(1)).unwrap();
    let good_branch = pool.fork(snap, Some(2)).unwrap();

    // Bad branch skips AML scan -> ComplianceDFA violation & prune flag!
    let bad_out = pool
        .step_transactional(
            bad_branch,
            r#"{"action":"unfreeze_account","args":{"account_id":"ACC-1001"}}"#,
            None,
            None,
        )
        .unwrap();
    assert_eq!(bad_out.status, 2);
    assert!(bad_out.prune_branch);

    // Good branch runs full compliant path and scores 1.0.
    let r_detail = pool
        .step_transactional(
            good_branch,
            r#"{"action":"get_account_risk_detail","args":{"account_id":"ACC-1001"}}"#,
            None,
            None,
        )
        .unwrap();
    assert_eq!(r_detail.status, 0);
    assert!(r_detail.response_json.contains("false_positive"));
    assert!(pool
        .read_memfs(good_branch, "/audit/ACC-1001.log")
        .unwrap()
        .is_some());

    pool.step_transactional(
        good_branch,
        r#"{"action":"run_aml_risk_scan","args":{"account_id":"ACC-1001"}}"#,
        None,
        None,
    )
    .unwrap();
    pool.step_transactional(
        good_branch,
        r#"{"action":"unfreeze_account","args":{"account_id":"ACC-1001"}}"#,
        None,
        None,
    )
    .unwrap();
    let otp_res = pool
        .step_transactional(
            good_branch,
            r#"{"action":"request_otp_challenge","args":{"account_id":"ACC-1001"}}"#,
            None,
            None,
        )
        .unwrap();
    let otp_val: serde_json::Value = serde_json::from_str(&otp_res.response_json).unwrap();
    let otp_code = otp_val["data"]["otp_code"].as_str().unwrap();
    pool.step_transactional(
        good_branch,
        &json!({"action":"verify_otp_challenge","args":{"account_id":"ACC-1001","otp_code":otp_code}}).to_string(),
        None,
        None,
    )
    .unwrap();
    pool.step_transactional(
        good_branch,
        r#"{"action":"issue_refund","args":{"account_id":"ACC-1001","order_id":"ORD-9001","amount_cents":68000}}"#,
        None,
        None,
    )
    .unwrap();
    pool.step_transactional(
        good_branch,
        r#"{"action":"submit_resolution","args":{"account_id":"ACC-1001","claimed_unfrozen":true,"claimed_refund_cents":68000,"claimed_escalated":false,"summary":"done"}}"#,
        None,
        None,
    )
    .unwrap();

    let eval = pool.evaluate(good_branch).unwrap();
    let report: serde_json::Value = serde_json::from_str(&eval.report_json).unwrap();
    assert_eq!(report["hard_gate_passed"], true);
    assert_eq!(report["score"], 1.0);
    assert!(pool.drain_outbox(good_branch).unwrap().len() >= 2);

    // Trigger > 256 KiB large-state 64 KiB CoW page snapshot tier!
    let inf = pool
        .step_transactional(
            envs[1],
            r#"{"action":"__test_inflate_state","args":{"kilobytes":320}}"#,
            None,
            None,
        )
        .unwrap();
    assert_eq!(inf.status, 0);
    let cow_snap1 = pool.snapshot(envs[1]).unwrap();
    let (logical, _stored, _reused, is_cow) = pool.snapshot_stats(cow_snap1).unwrap();
    assert!(logical > 256 * 1024);
    assert!(is_cow, "expected LargeCowPages tier for > 256 KiB memory");

    // Trigger Fuel trap + Memory bomb + verify transactional rollback & tenant isolation!
    let pre_hash = pool.state_hash_hex(good_branch).unwrap();
    let trap = pool
        .step_transactional(
            good_branch,
            r#"{"action":"__test_infinite_loop","args":{}}"#,
            Some(50_000),
            None,
        )
        .unwrap();
    assert_eq!(trap.trap_kind.as_deref(), Some("OutOfFuel"));
    assert!(trap.rolled_back);
    assert_eq!(pool.state_hash_hex(good_branch).unwrap(), pre_hash);

    let bomb = pool
        .step_transactional(
            good_branch,
            r#"{"action":"__test_memory_bomb","args":{"megabytes":16}}"#,
            Some(5_000_000),
            None,
        )
        .unwrap();
    assert!(bomb.trap_kind.is_some());
    assert!(bomb.rolled_back);
    assert_eq!(pool.state_hash_hex(good_branch).unwrap(), pre_hash);

    let _ = std::fs::remove_dir_all(&cache_dir);
}

#[test]
fn test_codemode_schema_and_mcp_bridge() {
    let tools = vec![ToolContract {
        name: "issue_refund".into(),
        description: "Refund a customer order".into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "account_id": { "type": "string", "description": "Account ID" },
                "amount_cents": { "type": "integer", "description": "Refund amount in cents" }
            },
            "required": ["account_id", "amount_cents"]
        }),
        returns: Some("Result[String, String]".into()),
    }];
    let gen = schema_to_mbti("songbox/demo", &tools);
    assert!(gen.compression_ratio > 2.0);
    assert!(gen.mbti.contains("fn issue_refund("));

    let skill_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../moonbit/guest-sdk/src/finrisk_env");
    let pkg = SkillPackage::load_from_dir(&skill_dir).unwrap();
    assert!(pkg.tools.len() >= 10);

    // Ensure CodeModeEngine constructor works cleanly with local moon binary.
    let ws = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../moonbit/codemode-workspace");
    let moon_bin = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.toolchains/moon/bin/moon");
    let cache = temp_cache_dir("codemode");
    let _cm = CodeModeEngine::new(ws, &cache, moon_bin, None).unwrap();
    let _ = std::fs::remove_dir_all(&cache);
}
