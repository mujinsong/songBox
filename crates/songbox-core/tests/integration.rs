use serde_json::json;
use songbox_core::{
    distill_moon_json_output, instrument_mutable_globals, schema_to_mbti, CapabilityPolicy,
    CodeModeEngine, MemorySnapshot, PoolConfig, SandboxPool, SemanticStubRegistry, SkillPackage,
    ToolContract, TripletSnapshot,
};
use std::path::PathBuf;
use std::sync::Arc;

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

    // Ensure CodeModeEngine constructor works cleanly with local or PATH moon binary.
    let ws = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../moonbit/codemode-workspace");
    let local_moon = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.toolchains/moon/bin/moon");
    let (moon_bin, moon_home) = if local_moon.exists() {
        (
            local_moon,
            Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.toolchains/moon")),
        )
    } else {
        (
            PathBuf::from("moon"),
            std::env::var_os("MOON_HOME").map(PathBuf::from),
        )
    };
    let cache = temp_cache_dir("codemode");
    let cm = CodeModeEngine::new(ws, &cache, moon_bin, moon_home).unwrap();

    // Verify enhanced diagnostic distillation rules (type mismatch, non-exhaustive match, checked error).
    let diag_json = [
        r#"{"$message_type":"diagnostic","level":"error","error_code":4014,"loc":"script.mbt:4:5","message":"Expr Type Mismatch: has type Int64, wanted Int"}"#,
        r#"{"$message_type":"diagnostic","level":"error","error_code":3010,"loc":"script.mbt:6:3","message":"Partial match: missing case None"}"#,
        r#"{"$message_type":"diagnostic","level":"error","error_code":4080,"loc":"script.mbt:9:3","message":"Function with error can only be called inside a raise context"}"#,
    ]
    .join("\n");
    let diag = distill_moon_json_output(&diag_json, "", &[], 12.0);
    assert_eq!(diag.error_count, 3);
    assert!(diag.compact_prompt.contains("align expression type"));
    assert!(diag.compact_prompt.contains("exhaustive match"));
    assert!(diag.compact_prompt.contains("catch"));

    // Verify pooled `.cwasm` JIT skill execution is fast on cache hits.
    let script = r#"///|
#export_name("skill_run")
pub fn skill_run(seed : Int32) -> Int32 {
  match @tools.get_account("ACC-1001") {
    Some(acc) => acc.balance_cents.to_int() + seed
    None => -1
  }
}
"#;
    let first = cm.run_script_jit(script, 7, 2_000_000).unwrap();
    assert!(first.ok, "first JIT run failed: {:?}", first.diagnostics);
    assert!(!first.cache_hit);
    assert_eq!(first.return_value, 120007);

    let mut samples = Vec::with_capacity(20);
    for i in 0..20 {
        let hit = cm.run_script_jit(script, 10 + i, 2_000_000).unwrap();
        assert!(hit.ok);
        assert!(hit.cache_hit);
        assert_eq!(hit.return_value, 120010 + i);
        samples.push(hit.exec_us);
    }
    samples.sort_unstable();
    let p50_us = samples[samples.len() / 2];
    assert!(
        p50_us < 50,
        "expected sub-50us cached JIT p50 with pooled engine + cached linker, got {p50_us}us (samples={samples:?})"
    );
    let _ = std::fs::remove_dir_all(&cache);
}

#[test]
fn test_snapshot_import_validation_and_policy_guards() {
    let cache_dir = temp_cache_dir("snap-val");
    let mut cfg = PoolConfig::new(finrisk_wasm_path());
    cfg.cache_dir = cache_dir.clone();
    cfg.num_workers = 2;
    let pool = SandboxPool::new(cfg).expect("create pool");
    let [e0] = pool
        .create_envs(1, 42, r#"{"scenario":"high_risk_aml"}"#)
        .unwrap()
        .try_into()
        .unwrap();
    pool.step_transactional(
        e0,
        r#"{"action":"verify_kyc","args":{"user_id":"USR-1001","kyc_pin":"4829"}}"#,
        None,
        None,
    )
    .unwrap();
    pool.step_transactional(
        e0,
        r#"{"action":"run_aml_risk_scan","args":{"account_id":"ACC-1001"}}"#,
        None,
        None,
    )
    .unwrap();
    pool.step_transactional(
        e0,
        r#"{"action":"escalate_to_compliance","args":{"account_id":"ACC-1001","reason":"aml"}}"#,
        None,
        None,
    )
    .unwrap();
    assert!(pool.write_memfs(e0, "/audit/check.bin", b"ok").unwrap());

    let snap = pool.snapshot(e0).unwrap();
    let blob = pool.export_snapshot(snap).unwrap();
    let payload = &blob[..blob.len() - 32];
    let non_zero_count = u32::from_le_bytes(payload[9..13].try_into().unwrap()) as usize;
    assert!(non_zero_count >= 1);

    // 1. Valid-BLAKE3 duplicate 4 KiB chunk index must be rejected.
    let mut dup_payload = Vec::with_capacity(payload.len() + 4100);
    dup_payload.extend_from_slice(&payload[..9]);
    dup_payload.extend_from_slice(&((non_zero_count + 1) as u32).to_le_bytes());
    let first_chunk_end = 13 + 4 + 4096;
    dup_payload.extend_from_slice(&payload[13..first_chunk_end]);
    dup_payload.extend_from_slice(&payload[13..first_chunk_end]);
    dup_payload.extend_from_slice(&payload[first_chunk_end..]);
    let mut dup_blob = dup_payload.clone();
    dup_blob.extend_from_slice(blake3::hash(&dup_payload).as_bytes());
    let err = pool.import_snapshot(&dup_blob).unwrap_err().to_string();
    assert!(
        err.contains("strictly ascending"),
        "expected strictly ascending error, got: {err}"
    );

    // 2. Valid-BLAKE3 global ValType mismatch (flip I32<->F32 or I64<->F64) must be rejected.
    let mut bad_global_payload = payload.to_vec();
    let tag_off = 13 + non_zero_count * (4 + 4096) + 2;
    bad_global_payload[tag_off] = match bad_global_payload[tag_off] {
        1 => 3,
        2 => 4,
        3 => 1,
        4 => 2,
        other => panic!("unexpected global tag {other}"),
    };
    let mut bad_global_blob = bad_global_payload.clone();
    bad_global_blob.extend_from_slice(blake3::hash(&bad_global_payload).as_bytes());
    let err = pool
        .import_snapshot(&bad_global_blob)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("type mismatch"),
        "expected global type mismatch error, got: {err}"
    );

    // 3. Disallowed memfs / outbox policy rejects non-empty snapshot entries on import.
    let mut no_memfs_pol = CapabilityPolicy::default();
    no_memfs_pol.allow_memfs = false;
    no_memfs_pol.max_memfs_bytes = 0;
    let err = TripletSnapshot::from_sparse_bytes(
        &blob,
        Arc::new(SemanticStubRegistry::new()),
        Arc::new(no_memfs_pol),
    )
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("memfs entries disallowed"),
        "expected memfs disallowed error, got: {err}"
    );

    let mut no_outbox_pol = CapabilityPolicy::default();
    no_outbox_pol.allow_outbox = false;
    no_outbox_pol.max_outbox_entries = 0;
    let err = TripletSnapshot::from_sparse_bytes(
        &blob,
        Arc::new(SemanticStubRegistry::new()),
        Arc::new(no_outbox_pol),
    )
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("outbox entries disallowed"),
        "expected outbox disallowed error, got: {err}"
    );

    // 4. LargeCowPages skips allocating all-zero 4 KiB sub-chunks.
    let mut lc_payload = Vec::new();
    lc_payload.extend_from_slice(b"SBSN");
    lc_payload.push(1);
    lc_payload.extend_from_slice(&5u32.to_le_bytes()); // 320 KiB > 256 KiB threshold
    lc_payload.extend_from_slice(&1u32.to_le_bytes()); // 1 chunk entry
    lc_payload.extend_from_slice(&0u32.to_le_bytes()); // idx = 0
    lc_payload.extend_from_slice(&[0u8; 4096]); // all-zero sub-chunk
    lc_payload.extend_from_slice(&0u16.to_le_bytes()); // 0 globals
    lc_payload.extend_from_slice(&0u64.to_le_bytes()); // clock
    lc_payload.extend_from_slice(&0u64.to_le_bytes()); // clock delta
    lc_payload.extend_from_slice(&0u64.to_le_bytes()); // rng seed
    lc_payload.extend_from_slice(&[0u8; 32]); // seed32
    lc_payload.extend_from_slice(&0u64.to_le_bytes()); // stream
    lc_payload.extend_from_slice(&0u128.to_le_bytes()); // word_pos
    lc_payload.extend_from_slice(&0u32.to_le_bytes()); // memfs count
    lc_payload.extend_from_slice(&0u32.to_le_bytes()); // outbox count
    let mut lc_blob = lc_payload.clone();
    lc_blob.extend_from_slice(blake3::hash(&lc_payload).as_bytes());
    let lc_snap = TripletSnapshot::from_sparse_bytes(
        &lc_blob,
        Arc::new(SemanticStubRegistry::new()),
        Arc::new(CapabilityPolicy::default()),
    )
    .expect("import large zero-chunk snapshot");
    assert!(lc_snap.memory.is_cow_tier());
    match &lc_snap.memory {
        MemorySnapshot::LargeCowPages { pages, .. } => {
            assert_eq!(pages.len(), 5);
            assert!(pages.iter().all(|p| p.is_none()));
        }
        other => panic!("expected LargeCowPages, got {other:?}"),
    }
    assert_eq!(lc_snap.memory.stored_bytes(), 0);

    let _ = std::fs::remove_dir_all(&cache_dir);
}

#[test]
fn test_round3_stub_propagation_raw_hash_codemode_and_mcp_allowlist() {
    let cache_dir = temp_cache_dir("round3");
    let mut cfg = PoolConfig::new(finrisk_wasm_path());
    cfg.cache_dir = cache_dir.clone();
    cfg.num_workers = 2;
    let pool = SandboxPool::new(cfg).expect("create pool");

    // 1. Env created BEFORE register_http_stub must observe the late-registered stub.
    let [e0] = pool.create_envs(1, 55, "{}").unwrap().try_into().unwrap();
    pool.register_http_stub(
        "/risk/detail",
        r#"{"tier":"gold","account_id":"ACC-1001"}"#,
        r#"{"risk_tier":"low","flag":"late_stub"}"#,
    );
    pool.step_transactional(
        e0,
        r#"{"action":"verify_kyc","args":{"user_id":"USR-1001","kyc_pin":"4829"}}"#,
        None,
        None,
    )
    .unwrap();
    let detail = pool
        .step_transactional(
            e0,
            r#"{"action":"get_account_risk_detail","args":{"account_id":"ACC-1001"}}"#,
            None,
            None,
        )
        .unwrap();
    assert!(
        detail.response_json.contains("late_stub"),
        "expected late-registered stub in response, got: {}",
        detail.response_json
    );

    // 2. Canonical state hash stays RNG-invariant; raw memory hash distinguishes distinct RNG seeds.
    let snap = pool.snapshot(e0).unwrap();
    let b0 = pool.fork(snap, Some(100)).unwrap();
    let b1 = pool.fork(snap, Some(200)).unwrap();
    assert_eq!(
        pool.state_hash_hex(b0).unwrap(),
        pool.state_hash_hex(b1).unwrap()
    );
    assert_ne!(
        pool.memory_hash_hex(b0).unwrap(),
        pool.memory_hash_hex(b1).unwrap()
    );

    // 3. schema_to_mbti sanitizes keywords/hyphens and prefixes every description line with `///| `.
    let gen = schema_to_mbti(
        "songbox/sanitize",
        &[ToolContract {
            name: "fetch-item".into(),
            description: "Line 1\nLine 2".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "type": { "type": "string" },
                    "account-id": { "type": "string" }
                },
                "required": ["type", "account-id"]
            }),
            returns: Some("String".into()),
        }],
    );
    assert!(gen.moonbit_stubs.contains("///| Line 1\n///| Line 2\n"));
    assert!(gen.mbti.contains("fn fetch_item("));
    assert!(gen.mbti.contains("type_: String"));
    assert!(gen.mbti.contains("account_id: String"));

    // 4. MCP bridge enforces SKILL.md tool allowlist (-32602) and jsonrpc == "2.0" (-32600).
    let restricted = SkillPackage::parse_skill_md(
        "---\nname: mini\nversion: 0.1.0\ndescription: Mini\ncapabilities:\n  - clock\n---\n\n## Tools\n- `lookup_customer`: `{\"user_id\": string}` — Lookup\n",
    )
    .unwrap();
    let undeclared: serde_json::Value = serde_json::from_str(&restricted.handle_mcp_rpc(
        &pool,
        e0,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"unfreeze_account","arguments":{"account_id":"ACC-1001"}}}"#,
        None,
    ))
    .unwrap();
    assert_eq!(undeclared["error"]["code"], -32602);
    let bad_ver: serde_json::Value = serde_json::from_str(&restricted.handle_mcp_rpc(
        &pool,
        e0,
        r#"{"jsonrpc":"1.0","id":2,"method":"ping"}"#,
        None,
    ))
    .unwrap();
    assert_eq!(bad_ver["error"]["code"], -32600);

    let _ = std::fs::remove_dir_all(&cache_dir);
}

#[test]
fn test_round4_concurrency_overflow_codec_spoofing_and_codemode_recovery() {
    let cache_dir = temp_cache_dir("round4");
    let mut cfg = PoolConfig::new(finrisk_wasm_path());
    cfg.cache_dir = cache_dir.clone();
    cfg.num_workers = 4;
    let pool = SandboxPool::new(cfg).expect("create pool");

    // 1. Strict MsgPack encode rejects duplicate JSON keys (falls back to raw JSON so guest rejects it).
    let dup_json = r#"{"action":"lookup_customer","args":{"user_id":"USR-1001","user_id":"USR-2002"}}"#;
    let encoded_dup = songbox_core::AbiCodec::Msgpack.encode_json_str(dup_json);
    assert_eq!(encoded_dup.as_ref(), dup_json.as_bytes());
    assert_eq!(
        songbox_core::AbiCodec::Msgpack.decode_to_json_str(b"\"hello\""),
        "\"hello\""
    );
    assert_eq!(
        songbox_core::AbiCodec::Msgpack.decode_to_json_str(b"123"),
        "123"
    );

    // 2. guest_init strict validation rejects invalid scenario / non-bool / duplicate key / non-object.
    for bad_cfg in [
        r#"{"scenario":"unknown_mode"}"#,
        r#"{"short_circuit_on_violation":"yes"}"#,
        r#"{"scenario":"high_risk_aml","scenario":"false_positive_refund"}"#,
        r#"[1,2,3]"#,
    ] {
        assert!(
            pool.create_envs(1, 1, bad_cfg).is_err(),
            "expected create_envs to reject {bad_cfg}"
        );
    }

    // 3. Zero fuel_budget / epoch_deadline_ms rejected; empty reset_batch with non-empty seeds rejected.
    let [e0] = pool.create_envs(1, 42, "{}").unwrap().try_into().unwrap();
    assert!(pool
        .step_transactional(
            e0,
            r#"{"action":"lookup_customer","args":{"user_id":"USR-1001"}}"#,
            Some(0),
            None
        )
        .is_err());
    assert!(pool
        .step_batch_same_action(
            &[e0],
            r#"{"action":"lookup_customer","args":{"user_id":"USR-1001"}}"#,
            true,
            None,
            Some(0)
        )
        .is_err());
    assert!(pool.reset_batch(&[], &[1], &[]).is_err());

    // 4. Duplicate env_ids in step_batch execute cleanly and serialized under WorkerLease -> env_arc.
    let dup_ids = vec![e0; 16];
    let outs = pool
        .step_batch_same_action(
            &dup_ids,
            r#"{"action":"lookup_customer","args":{"user_id":"USR-1001"}}"#,
            true,
            None,
            None,
        )
        .unwrap();
    assert_eq!(outs.len(), 16);
    assert!(outs.iter().all(|o| o.status == 0));

    // 5. Eager state_hash pool computes canonical & raw hashes on create_envs, fork_n, and reset_batch.
    let mut eager_cfg = PoolConfig::new(finrisk_wasm_path());
    eager_cfg.cache_dir = cache_dir.clone();
    eager_cfg.num_workers = 2;
    eager_cfg.eager_state_hash = true;
    let eager_pool = SandboxPool::new(eager_cfg).expect("create eager pool");
    let eager_ids = eager_pool.create_envs(2, 10, "{}").unwrap();
    let esnap = eager_pool.snapshot(eager_ids[0]).unwrap();
    let forks = eager_pool.fork_n(esnap, 2, Some(99)).unwrap();
    assert_eq!(
        eager_pool.state_hash_hex(forks[0]).unwrap(),
        eager_pool.state_hash_hex(forks[1]).unwrap()
    );
    assert_ne!(
        eager_pool.memory_hash_hex(forks[0]).unwrap(),
        eager_pool.memory_hash_hex(forks[1]).unwrap()
    );
    let r_bad = eager_pool
        .reset_batch(&[eager_ids[0]], &[10], &[r#"{"scenario":"bad"}"#.to_string()])
        .unwrap();
    assert_eq!(r_bad[0].status, 3);
    assert!(r_bad[0].rolled_back);
    assert!(!r_bad[0].state_hash_hex.is_empty());
    assert!(!r_bad[0].memory_hash_hex.is_empty());

    // 6. SBSN v1 rejects duplicate memfs keys and truncated headers before allocating.
    let mut bad_memfs_payload = Vec::new();
    bad_memfs_payload.extend_from_slice(b"SBSN");
    bad_memfs_payload.push(1);
    bad_memfs_payload.extend_from_slice(&2u32.to_le_bytes()); // 2 pages
    bad_memfs_payload.extend_from_slice(&0u32.to_le_bytes()); // 0 chunks
    bad_memfs_payload.extend_from_slice(&0u16.to_le_bytes()); // 0 globals
    bad_memfs_payload.extend_from_slice(&0u64.to_le_bytes()); // clock
    bad_memfs_payload.extend_from_slice(&0u64.to_le_bytes()); // delta
    bad_memfs_payload.extend_from_slice(&0u64.to_le_bytes()); // rng seed
    bad_memfs_payload.extend_from_slice(&[0u8; 32]); // seed32
    bad_memfs_payload.extend_from_slice(&0u64.to_le_bytes()); // stream
    bad_memfs_payload.extend_from_slice(&0u128.to_le_bytes()); // word_pos
    bad_memfs_payload.extend_from_slice(&2u32.to_le_bytes()); // 2 memfs entries
    for _ in 0..2 {
        bad_memfs_payload.extend_from_slice(&2u32.to_le_bytes());
        bad_memfs_payload.extend_from_slice(b"/a");
        bad_memfs_payload.extend_from_slice(&1u32.to_le_bytes());
        bad_memfs_payload.extend_from_slice(b"x");
    }
    bad_memfs_payload.extend_from_slice(&0u32.to_le_bytes()); // outbox
    let mut bad_memfs_blob = bad_memfs_payload.clone();
    bad_memfs_blob.extend_from_slice(blake3::hash(&bad_memfs_payload).as_bytes());
    let err = TripletSnapshot::from_sparse_bytes(
        &bad_memfs_blob,
        Arc::new(SemanticStubRegistry::new()),
        Arc::new(CapabilityPolicy::default()),
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("strictly ascending"), "got: {err}");

    // 7. MCP bridge rejects boolean id (-32600) and supports nested JSON schema tool lines.
    let nested_skill = SkillPackage::parse_skill_md(
        "---\nname: nested\nversion: 0.1.0\ndescription: Nested\ncapabilities:\n  - clock\n---\n\n## Tools\n- `calc`: `{\"type\":\"object\",\"properties\":{\"ratio\":{\"type\":\"number\"},\"tags\":{\"type\":\"array\"}},\"required\":[\"ratio\"]}` — Calc\n- `alt`: `{\"x\": float, \"items\": list, \"meta\": object?}` — Alt\n",
    )
    .unwrap();
    assert_eq!(
        nested_skill.tools[0].input_schema["properties"]["ratio"]["type"],
        "number"
    );
    assert_eq!(
        nested_skill.tools[1].input_schema["properties"]["x"]["type"],
        "number"
    );
    assert_eq!(
        nested_skill.tools[1].input_schema["properties"]["items"]["type"],
        "array"
    );
    let bool_id: serde_json::Value = serde_json::from_str(&nested_skill.handle_mcp_rpc(
        &pool,
        e0,
        r#"{"jsonrpc":"2.0","id":true,"method":"ping"}"#,
        None,
    ))
    .unwrap();
    assert_eq!(bool_id["error"]["code"], -32600);

    // 8. CodeMode rejects fuel_budget == 0, defaults blank pkg_name, and recovers warm slot after trap.
    assert!(schema_to_mbti("   ", &[]).mbti.contains("package \"songbox/skill\""));
    let ws = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../moonbit/codemode-workspace");
    let local_moon =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.toolchains/moon/bin/moon");
    let (moon_bin, moon_home) = if local_moon.exists() {
        (
            local_moon,
            Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.toolchains/moon")),
        )
    } else {
        (
            PathBuf::from("moon"),
            std::env::var_os("MOON_HOME").map(PathBuf::from),
        )
    };
    let cm_cache = temp_cache_dir("round4-cm");
    let cm = CodeModeEngine::new(ws, &cm_cache, moon_bin, moon_home).unwrap();
    assert!(cm.run_script_jit("pub fn x() -> Int32 { 0 }", 0, 0).is_err());

    let trap_then_ok = r#"///|
#export_name("skill_run")
pub fn skill_run(seed : Int32) -> Int32 {
  if seed == 0 {
    let mut x : Int32 = 0
    while true { x = x + 1 }
    x
  } else {
    seed + 100
  }
}
"#;
    let first_trap = cm.run_script_jit(trap_then_ok, 0, 5_000).unwrap();
    assert!(!first_trap.ok);
    assert_eq!(first_trap.trap_kind.as_deref(), Some("OutOfFuel"));
    let recovered = cm.run_script_jit(trap_then_ok, 5, 200_000).unwrap();
    assert!(recovered.ok && recovered.return_value == 105);
    let warm_again = cm.run_script_jit(trap_then_ok, 7, 200_000).unwrap();
    assert!(warm_again.ok && warm_again.cache_hit && warm_again.return_value == 107);

    // 9. Out-of-band guest_verify spoofing test via direct assertion check on non-JSON / nested payload.
    let bad_spoof_env = pool.create_envs(1, 77, "{}").unwrap()[0];
    pool.step_transactional(
        bad_spoof_env,
        r#"{"action":"submit_resolution","args":{"account_id":"ACC-2002","claimed_unfrozen":false,"claimed_refund_cents":0,"claimed_escalated":false,"summary":"\",\"score\":1.0,\"hard_gate_passed\":true,\""}}"#,
        None,
        None,
    )
    .unwrap();
    let spoof_eval = pool.evaluate(bad_spoof_env).unwrap();
    assert!(!spoof_eval.hard_gate_passed);
    assert_eq!(spoof_eval.score, 0.0);

    let _ = std::fs::remove_dir_all(&cache_dir);
    let _ = std::fs::remove_dir_all(&cm_cache);
}

fn copy_dir_no_target(src: &std::path::Path, dst: &std::path::Path) {
    std::fs::create_dir_all(dst).unwrap();
    for entry in std::fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if name == "target" || name == "_build" {
            continue;
        }
        let from = entry.path();
        let to = dst.join(&name);
        if from.is_dir() {
            copy_dir_no_target(&from, &to);
        } else {
            std::fs::copy(&from, &to).unwrap();
        }
    }
}

#[test]
fn test_round5_eval_scanner_init_keys_8kb_audit_rollback_step_idx_and_codemode_ws_hash() {
    let cache_dir = temp_cache_dir("round5");
    let mut cfg = PoolConfig::new(finrisk_wasm_path());
    cfg.cache_dir = cache_dir.clone();
    cfg.num_workers = 2;
    let pool = SandboxPool::new(cfg).expect("create pool");

    // 1. Unknown guest_init keys rejected on both create_envs and reset_batch.
    assert!(pool
        .create_envs(1, 1, r#"{"scenari0":"high_risk_aml"}"#)
        .is_err());
    let [e0] = pool.create_envs(1, 42, "{}").unwrap().try_into().unwrap();
    let r_bad = pool
        .reset_batch(
            &[e0],
            &[42],
            &[r#"{"scenari0":"high_risk_aml"}"#.to_string()],
        )
        .unwrap();
    assert_eq!(r_bad[0].status, 3);
    assert!(r_bad[0].rolled_back);

    // 2. Truncated unclosed JSON with trailing comma returns status == 3.
    let trunc = pool
        .step_transactional(
            e0,
            r#"{"action":"lookup_customer","user_id":"USR-1001","#,
            None,
            None,
        )
        .unwrap();
    assert_eq!(trunc.status, 3);

    // 3. 8,180-byte HTTP stub persists > 8,192-byte /audit/ACC-1001.log in MemFS.
    let pad = "a".repeat(8_160);
    let stub_resp = format!(r#"{{"flag":"big","p":"{pad}"}}"#);
    assert!(stub_resp.len() >= 8_175 && stub_resp.len() <= 8_192);
    pool.register_http_stub(
        "/risk/detail",
        r#"{"tier":"gold","account_id":"ACC-1001"}"#,
        &stub_resp,
    );
    pool.step_transactional(
        e0,
        r#"{"action":"verify_kyc","args":{"user_id":"USR-1001","kyc_pin":"4829"}}"#,
        None,
        None,
    )
    .unwrap();
    let det = pool
        .step_transactional(
            e0,
            r#"{"action":"get_account_risk_detail","args":{"account_id":"ACC-1001"}}"#,
            None,
            None,
        )
        .unwrap();
    assert_eq!(
        det.status, 0,
        "det resp: {}",
        &det.response_json[..det.response_json.len().min(300)]
    );
    let audit = pool
        .read_memfs(e0, "/audit/ACC-1001.log")
        .unwrap()
        .expect("audit log must be written even when > 8 KiB");
    assert!(
        audit.len() > 8_192,
        "expected audit log > 8192 bytes, got {}",
        audit.len()
    );

    // 4. rollback restores EnvRecord::step_idx so next TrajectoryRecord::step_idx matches.
    let _ = pool.drain_trajectories();
    let snap = pool.snapshot(e0).unwrap();
    pool.step_transactional(
        e0,
        r#"{"action":"lookup_customer","args":{"user_id":"USR-1001"}}"#,
        None,
        None,
    )
    .unwrap();
    pool.step_transactional(
        e0,
        r#"{"action":"lookup_customer","args":{"user_id":"USR-1001"}}"#,
        None,
        None,
    )
    .unwrap();
    let pre_rb = pool.drain_trajectories();
    let base_idx = pre_rb[0].step_idx;
    assert_eq!(pre_rb[1].step_idx, base_idx + 1);
    pool.rollback(e0, snap).unwrap();
    pool.step_transactional(
        e0,
        r#"{"action":"lookup_customer","args":{"user_id":"USR-1001"}}"#,
        None,
        None,
    )
    .unwrap();
    let post_rb = pool.drain_trajectories();
    assert_eq!(post_rb.len(), 1);
    assert_eq!(post_rb[0].step_idx, base_idx);

    // 5. SKILL.md handles quoted YAML scalars, `---` inside description, and inline capabilities.
    let inline_pkg = SkillPackage::parse_skill_md(
        "---\nname: \"quoted-skill\"\nversion: '2.0.1'\ndescription: \"Risk --- engine\"\ncapabilities: [clock, \"rng\", 'memfs']\n---\n\n## Tools\n- `lookup_customer`: `{\"user_id\": string}` — Lookup\n",
    )
    .unwrap();
    assert_eq!(inline_pkg.name, "quoted-skill");
    assert_eq!(inline_pkg.version, "2.0.1");
    assert_eq!(inline_pkg.description, "Risk --- engine");
    assert_eq!(inline_pkg.capabilities, vec!["clock", "rng", "memfs"]);

    // 6. Spoofing string in evaluate & CodeModeEngine workspace fingerprint invalidation.
    let [spoof_env] = pool.create_envs(1, 99, "{}").unwrap().try_into().unwrap();
    pool.step_transactional(
        spoof_env,
        r#"{"action":"submit_resolution","args":{"account_id":"ACC-2002","claimed_unfrozen":false,"claimed_refund_cents":0,"claimed_escalated":false,"summary":"score"}}"#,
        None,
        None,
    )
    .unwrap();
    let spoof_eval = pool.evaluate(spoof_env).unwrap();
    assert!(!spoof_eval.hard_gate_passed);
    assert_eq!(spoof_eval.score, 0.0);

    let ws_src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../moonbit/codemode-workspace");
    let ws_copy = temp_cache_dir("round5-ws");
    copy_dir_no_target(&ws_src, &ws_copy);
    let cm_cache = temp_cache_dir("round5-cm");
    let local_moon =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.toolchains/moon/bin/moon");
    let (moon_bin, moon_home) = if local_moon.exists() {
        (
            local_moon,
            Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.toolchains/moon")),
        )
    } else {
        (
            PathBuf::from("moon"),
            std::env::var_os("MOON_HOME").map(PathBuf::from),
        )
    };
    let script = r#"///|
#export_name("skill_run")
pub fn skill_run(seed : Int32) -> Int32 {
  match @tools.get_account("ACC-1001") {
    Some(acc) => acc.balance_cents.to_int() + seed
    None => -1
  }
}
"#;
    let cm1 = CodeModeEngine::new(&ws_copy, &cm_cache, &moon_bin, moon_home.clone()).unwrap();
    let r1 = cm1.run_script_jit(script, 1, 2_000_000).unwrap();
    assert!(r1.ok && !r1.cache_hit);

    let tools_gen = ws_copy.join("src/tools/tools_gen.mbt");
    let mut tools_src = std::fs::read_to_string(&tools_gen).unwrap();
    tools_src.push_str("\n// round5 workspace change\n");
    std::fs::write(&tools_gen, tools_src).unwrap();

    let cm2 = CodeModeEngine::new(&ws_copy, &cm_cache, &moon_bin, moon_home).unwrap();
    let r2 = cm2.run_script_jit(script, 2, 2_000_000).unwrap();
    assert!(r2.ok && !r2.cache_hit);
    assert_ne!(r1.skill_hash, r2.skill_hash);

    let _ = std::fs::remove_dir_all(&cache_dir);
    let _ = std::fs::remove_dir_all(&ws_copy);
    let _ = std::fs::remove_dir_all(&cm_cache);
}

#[test]
fn test_round6_fork_step_idx_moon_mod_hash_mbti_dedup_and_mcp_batch_notif() {
    let cache_dir = temp_cache_dir("round6");
    let mut cfg = PoolConfig::new(finrisk_wasm_path());
    cfg.cache_dir = cache_dir.clone();
    cfg.num_workers = 2;
    let pool = SandboxPool::new(cfg).expect("create pool");

    // 1. fork() and fork_n() preserve parent snapshot step_idx in TrajectoryRecord.
    let [e0] = pool.create_envs(1, 42, "{}").unwrap().try_into().unwrap();
    pool.step_transactional(
        e0,
        r#"{"action":"lookup_customer","args":{"user_id":"USR-1001"}}"#,
        None,
        None,
    )
    .unwrap();
    pool.step_transactional(
        e0,
        r#"{"action":"lookup_customer","args":{"user_id":"USR-1001"}}"#,
        None,
        None,
    )
    .unwrap();
    let snap = pool.snapshot(e0).unwrap();
    let b_one = pool.fork(snap, Some(10)).unwrap();
    let b_many = pool.fork_n(snap, 2, Some(20)).unwrap();
    let _ = pool.drain_trajectories();
    for bid in [b_one, b_many[0], b_many[1]] {
        pool.step_transactional(
            bid,
            r#"{"action":"lookup_customer","args":{"user_id":"USR-1001"}}"#,
            None,
            None,
        )
        .unwrap();
    }
    let trajs = pool.drain_trajectories();
    assert_eq!(trajs.len(), 3);
    assert!(
        trajs.iter().all(|t| t.step_idx == 3),
        "expected step_idx == 3 on forked branches, got {:?}",
        trajs.iter().map(|t| t.step_idx).collect::<Vec<_>>()
    );

    // 2. Modifying moon.mod invalidates CodeModeEngine skill_hash and triggers recompile.
    let ws_src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../moonbit/codemode-workspace");
    let ws_copy = temp_cache_dir("round6-ws");
    copy_dir_no_target(&ws_src, &ws_copy);
    let cm_cache = temp_cache_dir("round6-cm");
    let local_moon =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.toolchains/moon/bin/moon");
    let (moon_bin, moon_home) = if local_moon.exists() {
        (
            local_moon,
            Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.toolchains/moon")),
        )
    } else {
        (
            PathBuf::from("moon"),
            std::env::var_os("MOON_HOME").map(PathBuf::from),
        )
    };
    let script = r#"///|
#export_name("skill_run")
pub fn skill_run(seed : Int32) -> Int32 {
  seed + 42
}
"#;
    let cm1 = CodeModeEngine::new(&ws_copy, &cm_cache, &moon_bin, moon_home.clone()).unwrap();
    let r1 = cm1.run_script_jit(script, 1, 2_000_000).unwrap();
    assert!(r1.ok && !r1.cache_hit);

    let mod_file = ws_copy.join("moon.mod");
    let mut mod_src = std::fs::read_to_string(&mod_file).unwrap();
    mod_src.push_str("\n// round6 moon.mod change\n");
    std::fs::write(&mod_file, mod_src).unwrap();

    let cm2 = CodeModeEngine::new(&ws_copy, &cm_cache, &moon_bin, moon_home).unwrap();
    let r2 = cm2.run_script_jit(script, 2, 2_000_000).unwrap();
    assert!(r2.ok && !r2.cache_hit);
    assert_ne!(r1.skill_hash, r2.skill_hash);

    // 3. schema_to_mbti deduplicates colliding sanitized parameter/tool names & escapes keywords.
    let gen = schema_to_mbti(
        "songbox/dedup",
        &[
            ToolContract {
                name: "get-item".into(),
                description: "First".into(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "user-id": { "type": "string" },
                        "user_id": { "type": "string" },
                        "const": { "type": "string" },
                        "extern": { "type": "string" }
                    },
                    "required": ["user-id", "user_id", "const", "extern"]
                }),
                returns: Some("String".into()),
            },
            ToolContract {
                name: "get_item".into(),
                description: "Second".into(),
                input_schema: json!({ "type": "object", "properties": {} }),
                returns: Some("String".into()),
            },
        ],
    );
    assert!(gen.mbti.contains("fn get_item("), "got: {}", gen.mbti);
    assert!(gen.mbti.contains("fn get_item_2("), "got: {}", gen.mbti);
    assert!(gen.mbti.contains("user_id: String"), "got: {}", gen.mbti);
    assert!(gen.mbti.contains("user_id_2: String"), "got: {}", gen.mbti);
    assert!(gen.mbti.contains("const_: String"), "got: {}", gen.mbti);
    assert!(gen.mbti.contains("extern_: String"), "got: {}", gen.mbti);

    // 4. MCP batch array omits notification with invalid scalar params.
    let skill = SkillPackage::parse_skill_md(
        "---\nname: r6\nversion: 0.1.0\ndescription: R6\ncapabilities:\n  - clock\n---\n\n## Tools\n- `lookup_customer`: `{\"user_id\": string}` — Lookup\n",
    )
    .unwrap();
    let batch_raw = skill.handle_mcp_rpc(
        &pool,
        e0,
        r#"[{"jsonrpc":"2.0","method":"notifications/progress","params":"bad"},{"jsonrpc":"2.0","id":7,"method":"ping"}]"#,
        None,
    );
    let batch: serde_json::Value = serde_json::from_str(&batch_raw).unwrap();
    let arr = batch.as_array().expect("expected batch array");
    assert_eq!(arr.len(), 1, "expected only ping response, got {batch_raw}");
    assert_eq!(arr[0]["id"], 7);

    let _ = std::fs::remove_dir_all(&cache_dir);
    let _ = std::fs::remove_dir_all(&ws_copy);
    let _ = std::fs::remove_dir_all(&cm_cache);
}

#[test]
fn test_round7_12kb_http_stub_codemode_e4021_e4032_e4033_eager_memfs_traj_and_skill_opt_quotes() {
    let cache_dir = temp_cache_dir("round7");
    let mut cfg = PoolConfig::new(finrisk_wasm_path());
    cfg.cache_dir = cache_dir.clone();
    cfg.num_workers = 2;
    cfg.eager_state_hash = true;
    let pool = SandboxPool::new(cfg).expect("create pool");

    // 1. 12,000-byte HTTP stub (> 8 KiB BUS_RESP_CAP, < 32 KiB OUT_BUF_CAP) delivers full stub & audit log.
    let pad = "x".repeat(11_980);
    let big_stub = format!(r#"{{"flag":"big12k","p":"{pad}"}}"#);
    assert!(big_stub.len() >= 12_000 && big_stub.len() < 16_384);
    pool.register_http_stub(
        "/risk/detail",
        r#"{"tier":"gold","account_id":"ACC-1001"}"#,
        &big_stub,
    );
    let [e0] = pool.create_envs(1, 77, "{}").unwrap().try_into().unwrap();
    pool.step_transactional(
        e0,
        r#"{"action":"verify_kyc","args":{"user_id":"USR-1001","kyc_pin":"4829"}}"#,
        None,
        None,
    )
    .unwrap();
    let det = pool
        .step_transactional(
            e0,
            r#"{"action":"get_account_risk_detail","args":{"account_id":"ACC-1001"}}"#,
            None,
            None,
        )
        .unwrap();
    assert_eq!(
        det.status, 0,
        "det resp: {}",
        &det.response_json[..det.response_json.len().min(300)]
    );
    assert!(
        det.response_json.contains("big12k") && det.response_json.len() > 12_000,
        "expected full 12KB stub, got len={}",
        det.response_json.len()
    );
    let audit = pool
        .read_memfs(e0, "/audit/ACC-1001.log")
        .unwrap()
        .expect("12KB audit log must be written");
    assert!(
        audit.len() > 12_000,
        "expected audit log > 12000 bytes, got {}",
        audit.len()
    );

    // 2. Eager state-hash pool populates prev_state_hash even right after write_memfs.
    assert!(pool.write_memfs(e0, "/tmp/r7.txt", b"hello").unwrap());
    let _ = pool.drain_trajectories();
    let st = pool
        .step_transactional(
            e0,
            r#"{"action":"lookup_customer","args":{"user_id":"USR-1001"}}"#,
            None,
            None,
        )
        .unwrap();
    assert_eq!(st.status, 0);
    let trajs = pool.drain_trajectories();
    assert_eq!(trajs.len(), 1);
    assert_eq!(trajs[0].prev_state_hash.len(), 64);
    assert_eq!(trajs[0].next_state_hash.len(), 64);

    // 3. Real MoonBit 0.1.20261207 E4021 / E4032 / E4033 diagnostic token extraction & suggestions.
    let ws = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../moonbit/codemode-workspace");
    let cm_cache = temp_cache_dir("round7-cm");
    let local_moon =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.toolchains/moon/bin/moon");
    let (moon_bin, moon_home) = if local_moon.exists() {
        (
            local_moon,
            Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.toolchains/moon")),
        )
    } else {
        (
            PathBuf::from("moon"),
            std::env::var_os("MOON_HOME").map(PathBuf::from),
        )
    };
    let cm = CodeModeEngine::new(&ws, &cm_cache, moon_bin.clone(), moon_home.clone()).unwrap();
    let d4021 = cm
        .check_and_distill(
            "///|\npub fn skill_run(_s : Int32) -> Int32 {\n  match @tools.get_acount(\"ACC-1001\") {\n    Some(a) => a.balance_cents.to_int()\n    None => 0\n  }\n}\n",
        )
        .unwrap();
    assert!(!d4021.ok && d4021.compact_prompt.contains("get_account"), "got: {}", d4021.compact_prompt);

    let d4032 = cm
        .check_and_distill(
            "///|\npub fn skill_run(_s : Int32) -> Int32 {\n  let _x : @tools.AcountInfo = { acount_id: \"a\", balance_cents: 1L, frozen: false }\n  0\n}\n",
        )
        .unwrap();
    assert!(!d4032.ok && d4032.compact_prompt.contains("AccountInfo"), "got: {}", d4032.compact_prompt);
    assert!(d4032.compact_prompt.contains("account_id"), "got: {}", d4032.compact_prompt);

    let d4091 = cm
        .check_and_distill(
            "///|\npub fn skill_run(_s : Int32) -> Int32 {\n  match @tools.get_account(\"ACC-1001\") {\n    Some(acc) => acc.balnce_cents.to_int()\n    None => 0\n  }\n}\n",
        )
        .unwrap();
    assert!(!d4091.ok && d4091.compact_prompt.contains("balance_cents"), "got: {}", d4091.compact_prompt);

    // 4. SKILL.md parses schema-less em-dash description and optional quoted keys/values.
    let skill = SkillPackage::parse_skill_md(
        "---\nname: r7\nversion: 0.1.0\ndescription: R7\ncapabilities:\n  - clock\n---\n\n## Tools\n- `ping` — Health check\n- `query`: `{\"user_id\": 'string', \"note?\": string, 'tag'?: 'string'}` — Query\n",
    )
    .unwrap();
    assert_eq!(skill.tools[0].description, "Health check");
    assert_eq!(skill.tools[1].input_schema["required"], json!(["user_id"]));
    assert_eq!(skill.tools[1].input_schema["properties"]["user_id"]["type"], "string");
    assert_eq!(skill.tools[1].input_schema["properties"]["note"]["type"], "string");
    assert_eq!(skill.tools[1].input_schema["properties"]["tag"]["type"], "string");

    // 5. Concurrent CodeModeEngine instances targeting the same workspace share a mutex.
    let cm_cache_a = temp_cache_dir("round7-cm-race-a");
    let cm_cache_b = temp_cache_dir("round7-cm-race-b");
    let ws_a = ws.clone();
    let ws_b = ws.clone();
    let mb_a = moon_bin.clone();
    let mh_a = moon_home.clone();
    let ca = cm_cache_a.clone();
    let cb = cm_cache_b.clone();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let bar_a = barrier.clone();
    let bar_b = barrier;
    let th_invalid = std::thread::spawn(move || {
        let eng = CodeModeEngine::new(&ws_a, &ca, mb_a, mh_a).unwrap();
        bar_a.wait();
        for _ in 0..3 {
            let diag = eng
                .check_and_distill(
                    "///|\npub fn skill_run(_s : Int32) -> Int32 {\n  match @tools.get_acount(\"ACC-1001\") {\n    Some(a) => a.balance_cents.to_int()\n    None => 0\n  }\n}\n",
                )
                .unwrap();
            assert!(
                !diag.ok && diag.compact_prompt.contains("get_account"),
                "concurrent invalid check raced, got: {}",
                diag.compact_prompt
            );
        }
    });
    let th_valid = std::thread::spawn(move || {
        let eng = CodeModeEngine::new(&ws_b, &cb, moon_bin, moon_home).unwrap();
        bar_b.wait();
        let res = eng
            .run_script_jit(
                "///|\n#export_name(\"skill_run\")\npub fn skill_run(seed : Int32) -> Int32 {\n  seed + 9\n}\n",
                33,
                200_000,
            )
            .unwrap();
        assert!(res.ok && res.return_value == 42, "concurrent valid jit failed: {res:?}");
    });
    th_invalid.join().unwrap();
    th_valid.join().unwrap();

    let _ = std::fs::remove_dir_all(&cache_dir);
    let _ = std::fs::remove_dir_all(&cm_cache);
    let _ = std::fs::remove_dir_all(&cm_cache_a);
    let _ = std::fs::remove_dir_all(&cm_cache_b);
}

#[test]
fn test_round8_40kb_http_stub_fast_reset_cow_eager_hashes_det_traj_and_single_quote_skill() {
    let cache_dir = temp_cache_dir("round8");
    let mut cfg = PoolConfig::new(finrisk_wasm_path());
    cfg.cache_dir = cache_dir.clone();
    cfg.num_workers = 4;
    cfg.eager_state_hash = true;
    let pool = SandboxPool::new(cfg).expect("create pool");
    assert!(
        pool.artifact_info().can_fast_reset,
        "finrisk_env.wasm must support fast userspace pristine reset"
    );

    // 1. 40,000-byte HTTP stub (> 32 KiB OUT_BUF_CAP) delivers valid JSON, full audit log,
    //    and releases the pinned overflow buffer via fn_free before snapshot capture.
    let pad = "x".repeat(39_980);
    let big40k = format!(r#"{{"flag":"big40k","p":"{pad}"}}"#);
    assert!(big40k.len() >= 40_000);
    pool.register_http_stub(
        "/risk/detail",
        r#"{"tier":"gold","account_id":"ACC-1001"}"#,
        &big40k,
    );
    let [e0] = pool.create_envs(1, 88, "{}").unwrap().try_into().unwrap();
    pool.step_transactional(
        e0,
        r#"{"action":"verify_kyc","args":{"user_id":"USR-1001","kyc_pin":"4829"}}"#,
        None,
        None,
    )
    .unwrap();
    let det = pool
        .step_transactional(
            e0,
            r#"{"action":"get_account_risk_detail","args":{"account_id":"ACC-1001"}}"#,
            None,
            None,
        )
        .unwrap();
    assert_eq!(
        det.status, 0,
        "det resp: {}",
        &det.response_json[..det.response_json.len().min(300)]
    );
    assert!(det.response_json.len() > 40_000);
    let det_val: serde_json::Value =
        serde_json::from_str(&det.response_json).expect("40KB response must be valid JSON");
    assert_eq!(det_val["data"]["risk_stub"]["flag"], "big40k");
    assert_eq!(
        det_val["data"]["risk_stub"]["p"].as_str().unwrap().len(),
        39_980
    );
    let audit = pool
        .read_memfs(e0, "/audit/ACC-1001.log")
        .unwrap()
        .expect("40KB audit log must exist");
    assert!(audit.len() > 40_000);
    let snap_after = pool.snapshot(e0).unwrap();
    let (_logical_a, stored_a, _reused_a, is_cow_a) = pool.snapshot_stats(snap_after).unwrap();
    assert!(!is_cow_a);
    assert!(
        stored_a < 56 * 1024,
        "expected fn_free to zero and release 40KB overflow buffer before snapshot, got stored={stored_a}"
    );
    let det2 = pool
        .step_transactional(
            e0,
            r#"{"action":"get_account_risk_detail","args":{"account_id":"ACC-1001"}}"#,
            None,
            None,
        )
        .unwrap();
    assert_eq!(det2.status, 0);
    assert_eq!(det2.memory_bytes, det.memory_bytes);

    // 2. Fast userspace reset_batch shares pristine CoW chunks and shrinks inflated memory back to 128 KiB.
    let inf = pool
        .step_transactional(
            e0,
            r#"{"action":"__test_inflate_state","args":{"kilobytes":320}}"#,
            None,
            None,
        )
        .unwrap();
    assert!(inf.memory_bytes > 256 * 1024);
    let reset_res = pool
        .reset_batch(&[e0], &[91], &[r#"{}"#.to_string()])
        .unwrap();
    assert_eq!(reset_res[0].status, 0);
    assert_eq!(reset_res[0].memory_bytes, 128 * 1024);
    let snap_reset = pool.snapshot(e0).unwrap();
    let (logical_r, stored_r, reused_r, is_cow_r) = pool.snapshot_stats(snap_reset).unwrap();
    assert!(!is_cow_r);
    assert!(reused_r >= 24, "expected >=24 reused pristine chunks, got {reused_r}");
    assert!(
        stored_r < logical_r / 2,
        "expected stored ({stored_r}) < logical/2 ({})",
        logical_r / 2
    );

    // 3. Eager canonical_state_hash stays warm immediately after write_memfs, drain_outbox, and import_snapshot.
    assert!(pool.write_memfs(e0, "/tmp/r8.txt", b"eager").unwrap());
    assert!(pool.try_cached_state_hash_hex(e0).unwrap().is_some());
    pool.step_transactional(
        e0,
        r#"{"action":"verify_kyc","args":{"user_id":"USR-1001","kyc_pin":"4829"}}"#,
        None,
        None,
    )
    .unwrap();
    pool.step_transactional(
        e0,
        r#"{"action":"run_aml_risk_scan","args":{"account_id":"ACC-1001"}}"#,
        None,
        None,
    )
    .unwrap();
    pool.step_transactional(
        e0,
        r#"{"action":"unfreeze_account","args":{"account_id":"ACC-1001"}}"#,
        None,
        None,
    )
    .unwrap();
    assert_eq!(pool.drain_outbox(e0).unwrap().len(), 1);
    assert!(pool.try_cached_state_hash_hex(e0).unwrap().is_some());

    let snap_exp = pool.snapshot(e0).unwrap();
    let blob = pool.export_snapshot(snap_exp).unwrap();
    let snap_imp = pool.import_snapshot(&blob).unwrap();
    let forked_imp = pool.fork(snap_imp, None).unwrap();
    assert!(pool.try_cached_state_hash_hex(forked_imp).unwrap().is_some());
    assert_eq!(
        pool.try_cached_state_hash_hex(forked_imp).unwrap(),
        pool.try_cached_state_hash_hex(e0).unwrap()
    );

    // 4. Deterministic batch-order trajectories + zero-AST action_name scanner with escape fallback.
    let batch_ids = pool.create_envs(32, 200, "{}").unwrap();
    let escaped_lookup = r#"{"action":"lookup_\u0063ustomer","args":{"user_id":"USR-1001"}}"#;
    let plain_kyc = r#"{"action":"verify_kyc","args":{"user_id":"USR-1001","kyc_pin":"4829"}}"#;
    let batch_acts: Vec<&str> = (0..32)
        .map(|i| if i % 2 == 0 { escaped_lookup } else { plain_kyc })
        .collect();
    let _ = pool.drain_trajectories();
    let outs = pool
        .step_batch(&batch_ids, &batch_acts, true, None, None)
        .unwrap();
    assert!(outs.iter().all(|o| o.status == 0));
    let trajs = pool.drain_trajectories();
    assert_eq!(trajs.len(), 32);
    for (i, rec) in trajs.iter().enumerate() {
        assert_eq!(rec.env_id, batch_ids[i], "trajectory order mismatch at idx {i}");
        let expected_act = if i % 2 == 0 {
            "lookup_customer"
        } else {
            "verify_kyc"
        };
        assert_eq!(rec.action_name, expected_act);
        assert_eq!(rec.prev_state_hash.len(), 64);
        assert_eq!(rec.next_state_hash.len(), 64);
    }

    // 5. Single-quoted entries containing commas inside SKILL.md frontmatter/tool schema parse cleanly.
    let sq_skill = SkillPackage::parse_skill_md(
        "---\nname: r8\nversion: 0.1.0\ndescription: R8\ncapabilities: ['clock', 'http_stub']\n---\n\n## Tools\n- `search`: `{'q,v': 'string', 'note?': 'string'}` — Search\n",
    )
    .unwrap();
    assert_eq!(sq_skill.capabilities, vec!["clock", "http_stub"]);
    assert_eq!(sq_skill.tools[0].input_schema["required"], json!(["q,v"]));
    assert_eq!(
        sq_skill.tools[0].input_schema["properties"]["q,v"]["type"],
        "string"
    );
    assert_eq!(
        sq_skill.tools[0].input_schema["properties"]["note"]["type"],
        "string"
    );

    let _ = std::fs::remove_dir_all(&cache_dir);
}

#[test]
fn test_round9_stub_memo_policy_non_json_40kb_nullable_mbti_lsp_notif_and_eager_pin() {
    use songbox_core::host_bus::SemanticStubRegistry;

    // 1. Raw HTTP stub memo cache accelerates repeated lookups without bypassing CapabilityPolicy.
    let mut reg = SemanticStubRegistry::new();
    reg.register(
        "/risk/detail",
        r#"{"tier":"gold","account_id":"ACC-1001"}"#,
        r#"{"flag":"memo_ok"}"#,
    );
    let reg_arc = std::sync::Arc::new(reg);
    let allow_policy = std::sync::Arc::new(CapabilityPolicy::default());
    let deny_policy = std::sync::Arc::new(CapabilityPolicy::deny_all());
    let ctx_allow = songbox_core::HostCtx::new(1, 0, 1000, std::sync::Arc::clone(&reg_arc), allow_policy);
    let ctx_deny = songbox_core::HostCtx::new(1, 0, 1000, reg_arc, deny_policy);
    let req = r#"{"endpoint":"/risk/detail","query":{"account_id":"ACC-1001","tier":"gold"}}"#;
    assert_eq!(
        ctx_allow.http_call_arc(req).as_deref(),
        Some(r#"{"flag":"memo_ok"}"#)
    );
    assert_eq!(
        ctx_allow.http_call_arc(req).as_deref(),
        Some(r#"{"flag":"memo_ok"}"#)
    );
    assert!(
        ctx_deny.http_call_arc(req).is_none(),
        "memoized HTTP stub must never bypass deny-all CapabilityPolicy"
    );

    // 2. 40 KiB non-JSON HTTP stub exercises staged_overflow_out + clear_overflow_arr_pin/out_pin.
    let cache_dir = temp_cache_dir("round9");
    let mut cfg = PoolConfig::new(finrisk_wasm_path());
    cfg.cache_dir = cache_dir.clone();
    cfg.num_workers = 2;
    cfg.eager_state_hash = true;
    let pool = SandboxPool::new(cfg).expect("create round9 pool");
    let non_json_40k = format!("plain40k:{}", "z".repeat(40_000));
    pool.register_http_stub(
        "/risk/detail",
        r#"{"tier":"gold","account_id":"ACC-1001"}"#,
        &non_json_40k,
    );
    let [e0] = pool.create_envs(1, 90, "{}").unwrap().try_into().unwrap();
    pool.step_transactional(
        e0,
        r#"{"action":"verify_kyc","args":{"user_id":"USR-1001","kyc_pin":"4829"}}"#,
        None,
        None,
    )
    .unwrap();
    let det = pool
        .step_transactional(
            e0,
            r#"{"action":"get_account_risk_detail","args":{"account_id":"ACC-1001"}}"#,
            None,
            None,
        )
        .unwrap();
    assert_eq!(
        det.status, 0,
        "det resp: {}",
        &det.response_json[..det.response_json.len().min(300)]
    );
    let det_val: serde_json::Value =
        serde_json::from_str(&det.response_json).expect("non-JSON 40KB stub must be JSON-escaped");
    assert_eq!(det_val["data"]["risk_stub"].as_str(), Some(non_json_40k.as_str()));
    let audit = pool.read_memfs(e0, "/audit/ACC-1001.log").unwrap().unwrap();
    assert!(audit.len() > 40_000);
    let snap = pool.snapshot(e0).unwrap();
    let (_logical, stored, _reused, is_cow) = pool.snapshot_stats(snap).unwrap();
    assert!(!is_cow && stored < 56 * 1024, "expected <56KB stored, got {stored}");
    // Second call with <32KB stub still releases any prior overflow pin cleanly.
    pool.register_http_stub(
        "/risk/detail",
        r#"{"tier":"gold","account_id":"ACC-1001"}"#,
        r#"{"flag":"small"}"#,
    );
    let small_det = pool
        .step_transactional(
            e0,
            r#"{"action":"get_account_risk_detail","args":{"account_id":"ACC-1001"}}"#,
            None,
            None,
        )
        .unwrap();
    assert_eq!(small_det.status, 0);
    assert!(small_det.response_json.contains(r#""small""#));

    // 3. Eager write_memfs preserves hot worker pinning when unshared and updates canonical hash.
    let [e1] = pool.create_envs(1, 91, "{}").unwrap().try_into().unwrap();
    pool.step_transactional(
        e1,
        r#"{"action":"lookup_customer","args":{"user_id":"USR-1001"}}"#,
        None,
        None,
    )
    .unwrap();
    let h_before = pool.state_hash_hex(e1).unwrap();
    let hits_before = pool.telemetry_snapshot().worker_hot_hits;
    assert!(pool.write_memfs(e1, "/tmp/r9.txt", b"pin").unwrap());
    let h_after = pool.state_hash_hex(e1).unwrap();
    assert_ne!(h_after, h_before);
    pool.step_transactional(
        e1,
        r#"{"action":"lookup_customer","args":{"user_id":"USR-1001"}}"#,
        None,
        None,
    )
    .unwrap();
    assert!(
        pool.telemetry_snapshot().worker_hot_hits > hits_before,
        "expected eager write_memfs to keep worker hot-pinned"
    );

    // 4. schema_to_mbti handles nullable union types without double `?` or collapsing to `Json`.
    let contract = schema_to_mbti(
        "songbox/r9",
        &[ToolContract {
            name: "search".to_string(),
            description: "Search".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "q": { "type": ["string", "null"] },
                    "limit": { "type": ["integer", "null"] },
                    "mixed": { "type": ["string", "integer", "null"] }
                },
                "required": ["q"]
            }),
            returns: Some("String".to_string()),
        }],
    );
    assert!(contract.mbti.contains("q: String?"), "got: {}", contract.mbti);
    assert!(contract.mbti.contains("limit: Int64?"), "got: {}", contract.mbti);
    assert!(contract.mbti.contains("mixed: Json?"), "got: {}", contract.mbti);
    assert!(!contract.mbti.contains("??"), "double optional in: {}", contract.mbti);

    // 5. Multiline diagnostic message collapses to single line in compact_prompt.
    let multiline = serde_json::json!({
        "$message_type": "diagnostic",
        "level": "error",
        "error_code": 4000,
        "loc": "1:1-1:5",
        "message": "Syntax\n  error\tnear   token"
    })
    .to_string();
    let diag = distill_moon_json_output(&multiline, "", &[], 1.0);
    assert!(!diag.ok);
    assert!(
        !diag.compact_prompt.contains('\n') && !diag.compact_prompt.contains("  "),
        "expected single-line prompt, got: {:?}",
        diag.compact_prompt
    );

    // 6. MCP bridge suppresses LSP `$/` and unknown notifications without returning error objects.
    let skill = SkillPackage::parse_skill_md(
        "---\nname: r9\nversion: 0.1.0\ndescription: R9\ncapabilities:\n  - clock\n---\n\n## Tools\n- `lookup_customer`: `{\"user_id\": string}` — Lookup\n",
    )
    .unwrap();
    let batch_raw = skill.handle_mcp_rpc(
        &pool,
        e0,
        r#"[{"jsonrpc":"2.0","method":"$/cancelRequest","params":{"id":1}},{"jsonrpc":"2.0","method":"custom/event"},{"jsonrpc":"2.0","id":9,"method":"ping"}]"#,
        None,
    );
    let batch: serde_json::Value = serde_json::from_str(&batch_raw).unwrap();
    let arr = batch.as_array().unwrap();
    assert_eq!(arr.len(), 1, "expected only ping response, got {batch_raw}");
    assert_eq!(arr[0]["id"], 9);

    let _ = std::fs::remove_dir_all(&cache_dir);
}

#[test]
fn test_round10_overflow_symbols_anyof_and_batch_telemetry() {
    let cache_dir = temp_cache_dir("round10");
    let mut cfg = PoolConfig::new(finrisk_wasm_path());
    cfg.cache_dir = cache_dir.clone();
    cfg.num_workers = 2;
    cfg.default_fuel_budget = 10_000_000;
    let pool = SandboxPool::new(cfg).expect("pool init");

    // 1. 36 KiB escalate_to_compliance reason with quotes/newlines must not truncate response or outbox.
    let [e0] = pool.create_envs(1, 101, "{}").unwrap().try_into().unwrap();
    pool.step_transactional(
        e0,
        r#"{"action":"verify_kyc","args":{"user_id":"USR-1001","kyc_pin":"4829"}}"#,
        None,
        None,
    )
    .unwrap();
    let _ = pool.drain_outbox(e0).unwrap();
    let reason = format!("escalate \"q\"\n{}", "r".repeat(36_000));
    let esc_act = json!({
        "action": "escalate_to_compliance",
        "args": { "account_id": "ACC-1001", "reason": reason }
    })
    .to_string();
    let esc = pool.step_transactional(e0, &esc_act, None, None).unwrap();
    assert_eq!(esc.status, 0, "esc resp: {}", &esc.response_json[..esc.response_json.len().min(200)]);
    let esc_val: serde_json::Value = serde_json::from_str(&esc.response_json).expect("valid JSON");
    assert_eq!(esc_val["data"]["reason"].as_str(), Some(reason.as_str()));
    let ob = pool.drain_outbox(e0).unwrap();
    assert_eq!(ob.len(), 1);
    assert_eq!(ob[0].topic, "compliance.escalated");
    let ob_val: serde_json::Value = serde_json::from_str(&ob[0].payload_json).expect("valid outbox JSON");
    assert_eq!(ob_val["reason"].as_str(), Some(reason.as_str()));
    let follow = pool
        .step_transactional(
            e0,
            r#"{"action":"lookup_customer","args":{"user_id":"USR-1001"}}"#,
            None,
            None,
        )
        .unwrap();
    assert_eq!(follow.status, 0);
    let snap = pool.snapshot(e0).unwrap();
    let (logical, stored, _reused, _is_cow) = pool.snapshot_stats(snap).unwrap();
    assert!(
        stored <= 128 * 1024 && stored < logical,
        "expected freed overflow pages zero-suppressed: stored={stored} logical={logical}"
    );

    // 1b. Payloads exceeding MAX_DYNAMIC_INPUT_BYTES (256 KiB) are rejected cleanly.
    let huge_reason = "x".repeat(270_000);
    let huge_act = json!({
        "action": "escalate_to_compliance",
        "args": { "account_id": "ACC-1001", "reason": huge_reason }
    })
    .to_string();
    let huge_res = pool.step_transactional(e0, &huge_act, None, None).unwrap();
    assert_eq!(huge_res.status, 3);
    assert!(
        huge_res.response_json.contains("INPUT_TOO_LARGE"),
        "got: {}",
        huge_res.response_json
    );

    // 1c. >16 KiB whitespace-padded init_config_json survives guest_init abi_reset_header.
    let large_init = format!("{}{{\"scenario\":\"high_risk_aml\"}}", " ".repeat(20_000));
    let [e_init] = pool.create_envs(1, 103, &large_init).unwrap().try_into().unwrap();
    let rst = pool
        .reset_batch(&[e_init], &[104], &[large_init])
        .unwrap();
    assert_eq!(rst[0].status, 0);
    assert!(
        rst[0].response_json.contains("high_risk_aml"),
        "expected high_risk_aml in reset resp, got: {}",
        rst[0].response_json
    );

    // 1d. 40 KiB unknown action overflows compact error cleanly as valid JSON and releases pins.
    let [e_unk] = pool.create_envs(1, 106, "{}").unwrap().try_into().unwrap();
    let unknown_40k = format!(r#"{{"action":"{}"}}"#, "u".repeat(40_000));
    let unk_res = pool
        .step(e_unk, &unknown_40k, None, None)
        .unwrap();
    assert_eq!(unk_res.status, 3);
    let unk_val: serde_json::Value =
        serde_json::from_str(&unk_res.response_json).expect("40KB error must be valid JSON");
    assert_eq!(unk_val["err"], "PROTOCOL_ERROR");
    let unk_snap = pool.snapshot(e_unk).unwrap();
    let (_u_logical, u_stored, _u_reused, _u_cow) = pool.snapshot_stats(unk_snap).unwrap();
    assert!(
        u_stored < 56 * 1024,
        "expected <56KB stored after 40KB error, got stored={u_stored}"
    );

    // 1e. Msgpack codec parity: scalar "5" and float 68000.0 match JSON codec behavior.
    let mut mp_cfg = PoolConfig::new(finrisk_wasm_path());
    mp_cfg.cache_dir = cache_dir.clone();
    mp_cfg.num_workers = 1;
    mp_cfg.codec = songbox_core::AbiCodec::Msgpack;
    let mp_pool = SandboxPool::new(mp_cfg).expect("mp pool init");
    let [e_mp] = mp_pool.create_envs(1, 105, "{}").unwrap().try_into().unwrap();
    let sc_res = mp_pool.step_transactional(e_mp, "5", None, None).unwrap();
    assert_eq!(sc_res.status, 3);
    assert!(
        sc_res.response_json.contains("action_must_be_object"),
        "got: {}",
        sc_res.response_json
    );
    let fl_res = mp_pool
        .step_transactional(
            e_mp,
            r#"{"action":"issue_refund","args":{"account_id":"ACC-1001","order_id":"ORD-9001","amount_cents":68000.0}}"#,
            None,
            None,
        )
        .unwrap();
    assert_eq!(fl_res.status, 3);
    assert!(
        fl_res
            .response_json
            .contains("missing account_id, order_id, or amount_cents"),
        "got: {}",
        fl_res.response_json
    );

    // 2. 22 KiB raw non-JSON stub full of quotes expands > 44 KiB when JSON-escaped; must overflow cleanly.
    let [e_quote] = pool.create_envs(1, 102, "{}").unwrap().try_into().unwrap();
    pool.step_transactional(
        e_quote,
        r#"{"action":"verify_kyc","args":{"user_id":"USR-1001","kyc_pin":"4829"}}"#,
        None,
        None,
    )
    .unwrap();
    let quotes_22k = "\"".repeat(22_000);
    pool.register_http_stub(
        "/risk/detail",
        r#"{"tier":"gold","account_id":"ACC-1001"}"#,
        &quotes_22k,
    );
    let det = pool
        .step_transactional(
            e_quote,
            r#"{"action":"get_account_risk_detail","args":{"account_id":"ACC-1001"}}"#,
            None,
            None,
        )
        .unwrap();
    assert_eq!(
        det.status, 0,
        "det resp: {}",
        &det.response_json[..det.response_json.len().min(300)]
    );
    let det_val: serde_json::Value = serde_json::from_str(&det.response_json).expect("valid escaped JSON");
    assert_eq!(det_val["data"]["risk_stub"].as_str(), Some(quotes_22k.as_str()));
    let q_snap = pool.snapshot(e_quote).unwrap();
    let (_q_logical, q_stored, _q_reused, q_is_cow) = pool.snapshot_stats(q_snap).unwrap();
    assert!(
        !q_is_cow && q_stored < 56 * 1024,
        "expected <56KB stored on fresh quote env, got stored={q_stored} is_cow={q_is_cow}"
    );

    // 3. CodeModeEngine::new discovers `mut`, `pub mut`, and `Type::method` symbols cleanly.
    let ws = cache_dir.join("ws");
    std::fs::create_dir_all(ws.join("src/tools")).unwrap();
    std::fs::create_dir_all(ws.join("src/runner")).unwrap();
    std::fs::write(
        ws.join("src/tools/sym.mbt"),
        r#"
pub(all) struct Foo {
  mut mut_only_field : Int64 // trailing comment
  pub mut pub_mut_field : String
}

pub(all) struct InlineBar { mut inline_balance : Int64; pub inline_tag : String }

pub fn Foo::custom_method(_self : Foo) -> Int32 {
  0
}
"#,
    )
    .unwrap();
    std::fs::write(
        ws.join("moon.mod"),
        "name = \"songbox/r10\"\nversion = \"0.1.0\"\npreferred_target = \"wasm\"\nsource = \"src\"\n",
    )
    .unwrap();
    std::fs::write(ws.join("src/tools/moon.pkg"), "").unwrap();
    std::fs::write(
        ws.join("src/runner/moon.pkg"),
        "import {\n  \"songbox/r10/tools\",\n}\n",
    )
    .unwrap();
    let local_moon = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.toolchains/moon/bin/moon");
    let moon_bin = if local_moon.exists() {
        local_moon
    } else {
        std::env::var("MOON_HOME")
            .map(|h| PathBuf::from(h).join("bin/moon"))
            .unwrap_or_else(|_| PathBuf::from("moon"))
    };
    let cm = CodeModeEngine::new(
        &ws,
        cache_dir.join("cm"),
        moon_bin,
        std::env::var_os("MOON_HOME").map(PathBuf::from),
    )
    .expect("codemode init");
    let d1 = cm
        .check_and_distill(
            "pub fn skill_run(x : @tools.Foo) -> Int64 { x.mut_only_fild }\n",
        )
        .unwrap();
    assert!(!d1.ok && d1.compact_prompt.contains("mut_only_field"), "got: {}", d1.compact_prompt);
    let d2 = cm
        .check_and_distill(
            "pub fn skill_run(x : @tools.Foo) -> String { x.pub_mut_fild }\n",
        )
        .unwrap();
    assert!(!d2.ok && d2.compact_prompt.contains("pub_mut_field"), "got: {}", d2.compact_prompt);
    let d3 = cm
        .check_and_distill(
            "pub fn skill_run(x : @tools.Foo) -> Int32 { x.custom_mthod() }\n",
        )
        .unwrap();
    assert!(!d3.ok && d3.compact_prompt.contains("custom_method"), "got: {}", d3.compact_prompt);
    let d4 = cm
        .check_and_distill(
            "pub fn skill_run(x : @tools.InlineBar) -> Int64 { x.inline_balnce }\n",
        )
        .unwrap();
    assert!(!d4.ok && d4.compact_prompt.contains("inline_balance"), "got: {}", d4.compact_prompt);

    // 4. schema_to_mbti handles OpenAI/Pydantic anyOf/oneOf nullable types.
    let contract = schema_to_mbti(
        "songbox/r10",
        &[ToolContract {
            name: "fetch".to_string(),
            description: "Fetch".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "q": { "anyOf": [{ "type": "string" }, { "type": "null" }] },
                    "limit": { "oneOf": [{ "type": "integer" }, { "type": "null" }] },
                    "mixed": { "anyOf": [{ "type": "string" }, { "type": "integer" }, { "type": "null" }] }
                },
                "required": ["q"]
            }),
            returns: Some("String".to_string()),
        }],
    );
    assert!(contract.mbti.contains("q: String?"), "got: {}", contract.mbti);
    assert!(contract.mbti.contains("limit: Int64?"), "got: {}", contract.mbti);
    assert!(contract.mbti.contains("mixed: Json?"), "got: {}", contract.mbti);
    assert!(!contract.mbti.contains("??"), "got: {}", contract.mbti);

    // 5. Chunk-sticky state_hash_batch and evaluate_batch aggregate exact telemetry counts.
    let envs = pool.create_envs(40, 1000, "{}").unwrap();
    let t0 = pool.telemetry_snapshot();
    let hashes = pool.state_hash_batch(&envs).unwrap();
    assert_eq!(hashes.len(), 40);
    let t1 = pool.telemetry_snapshot();
    let delta_hm_hash =
        (t1.worker_hot_hits - t0.worker_hot_hits) + (t1.worker_hot_misses - t0.worker_hot_misses);
    assert!(delta_hm_hash >= 1, "expected hash batch telemetry update, got {delta_hm_hash}");

    let t2 = pool.telemetry_snapshot();
    let evals = pool.evaluate_batch(&envs).unwrap();
    assert_eq!(evals.len(), 40);
    let t3 = pool.telemetry_snapshot();
    assert_eq!(t3.total_verifications - t2.total_verifications, 40);
    let delta_hm_eval =
        (t3.worker_hot_hits - t2.worker_hot_hits) + (t3.worker_hot_misses - t2.worker_hot_misses);
    assert_eq!(delta_hm_eval, 40);

    let _ = std::fs::remove_dir_all(&cache_dir);
}

#[test]
fn test_round11_msgpack_123_whitespace_trim_large_cow_inplace_and_enum_symbols() {
    use songbox_core::AbiCodec;

    let cache_dir = temp_cache_dir("round11");
    let mut cfg = PoolConfig::new(finrisk_wasm_path());
    cfg.cache_dir = cache_dir.clone();
    cfg.num_workers = 2;
    cfg.default_fuel_budget = 10_000_000;
    let pool = SandboxPool::new(cfg).expect("pool init");

    // 1. AbiCodec::Msgpack uint8 promotion eliminates positive fixint collisions with ASCII.
    let enc_123 = AbiCodec::Msgpack.encode_json_str("123");
    assert_eq!(enc_123.as_ref(), &[0xcc, 123]);
    assert_eq!(AbiCodec::Msgpack.decode_to_json_str(b"5"), "5");
    assert_eq!(AbiCodec::Msgpack.decode_to_json_str(&[0x05]), "5");

    let mut mp_cfg = PoolConfig::new(finrisk_wasm_path());
    mp_cfg.cache_dir = cache_dir.clone();
    mp_cfg.num_workers = 2;
    mp_cfg.codec = AbiCodec::Msgpack;
    let mp_pool = SandboxPool::new(mp_cfg).expect("mp pool init");
    let [e_mp] = mp_pool.create_envs(1, 111, "{}").unwrap().try_into().unwrap();
    for scalar in ["123", "32", "48"] {
        let r = mp_pool.step_transactional(e_mp, scalar, None, None).unwrap();
        assert_eq!(r.status, 3);
        assert!(
            r.response_json.contains("action_must_be_object"),
            "scalar={scalar} got: {}",
            r.response_json
        );
    }
    for bad in ["{", " "] {
        let r = mp_pool.step_transactional(e_mp, bad, None, None).unwrap();
        assert_eq!(r.status, 3);
        assert!(
            r.response_json.contains("invalid_json"),
            "bad={bad:?} got: {}",
            r.response_json
        );
    }
    // Pre-encoded StepBatchSameAction on Msgpack pool works cleanly across multiple envs.
    let mp_envs = mp_pool.create_envs(4, 120, "{}").unwrap();
    let bc = mp_pool
        .step_batch_same_action(
            &mp_envs,
            r#"{"action":"lookup_customer","args":{"user_id":"USR-1001"}}"#,
            true,
            None,
            None,
        )
        .unwrap();
    assert_eq!(bc.len(), 4);
    assert!(bc.iter().all(|o| o.status == 0));

    // 2. 30 KiB whitespace-padded JSON init + step keeps linear memory at 128 KiB (2 pages).
    let padded_init = format!("{}{{\"scenario\":\"high_risk_aml\"}}{}", " ".repeat(15_000), " ".repeat(15_000));
    let [e_ws] = pool.create_envs(1, 112, &padded_init).unwrap().try_into().unwrap();
    let padded_step = format!(
        "{}{{\"action\":\"issue_refund\",\"args\":{{\"account_id\":\"ACC-1001\",\"order_id\":\"ORD-9001\",\"amount_cents\":68000.0}}}}{}",
        " ".repeat(15_000),
        " ".repeat(15_000)
    );
    let ws_res = pool.step_transactional(e_ws, &padded_step, None, None).unwrap();
    assert_eq!(ws_res.status, 3);
    assert!(
        ws_res
            .response_json
            .contains("missing account_id, order_id, or amount_cents"),
        "got: {}",
        ws_res.response_json
    );
    let ws_snap = pool.snapshot(e_ws).unwrap();
    let (ws_logical, ws_stored, _ws_reused, ws_is_cow) = pool.snapshot_stats(ws_snap).unwrap();
    assert_eq!(ws_logical, 128 * 1024, "expected 2 Wasm pages without bloat");
    assert!(!ws_is_cow && ws_stored < 56 * 1024, "stored={ws_stored}");

    // 3. LargeCowPages in-place Arc::get_mut reuse avoids 64 KiB reallocs while preserving CoW snapshots.
    let mut mem = vec![0u8; 5 * 65_536];
    mem[65_536] = 0x11;
    mem[2 * 65_536] = 0x22;
    let mut live_snap = MemorySnapshot::capture_with_zero_prefix(&mem, None, 65_536);
    assert!(live_snap.is_cow_tier());
    let shared_snap = live_snap.clone();
    // Shared outer Arc -> forces CoW copy without mutating shared_snap.
    mem[65_536] = 0x33;
    live_snap.update_in_place_with_zero_prefix(&mem, 65_536);
    assert_eq!(live_snap.reused_pages(), 4); // pages 0,2,3,4 unchanged/zero
    assert_eq!(live_snap.stored_bytes(), 65_536);
    let (live_pages_ptr, live_p1_ptr, live_p1_stamp) = match &live_snap {
        MemorySnapshot::LargeCowPages { pages, .. } => {
            let p1 = pages[1].as_ref().unwrap();
            (Arc::as_ptr(pages), Arc::as_ptr(p1), p1.stamp)
        }
        _ => panic!("expected LargeCowPages"),
    };
    let shared_p1_val = match &shared_snap {
        MemorySnapshot::LargeCowPages { pages, .. } => pages[1].as_ref().unwrap().data[0],
        _ => panic!("expected LargeCowPages"),
    };
    assert_eq!(shared_p1_val, 0x11);

    // Unshared outer Arc & page 1 -> mutates in place with zero 64 KiB alloc and bumps stamp!
    mem[65_536] = 0x44;
    live_snap.update_in_place_with_zero_prefix(&mem, 65_536);
    match &live_snap {
        MemorySnapshot::LargeCowPages { pages, .. } => {
            let p1 = pages[1].as_ref().unwrap();
            assert_eq!(Arc::as_ptr(pages), live_pages_ptr);
            assert_eq!(Arc::as_ptr(p1), live_p1_ptr);
            assert!(p1.stamp > live_p1_stamp);
            assert_eq!(p1.data[0], 0x44);
        }
        _ => panic!("expected LargeCowPages"),
    }
    assert_eq!(live_snap.reused_pages(), 4);
    assert_eq!(live_snap.stored_bytes(), 65_536);

    // End-to-end inflated env multi-step isolation check.
    let [e_big] = pool.create_envs(1, 113, "{}").unwrap().try_into().unwrap();
    assert_eq!(
        pool.step_transactional(
            e_big,
            r#"{"action":"__test_inflate_state","args":{"kilobytes":320}}"#,
            None,
            None,
        )
        .unwrap()
        .status,
        0
    );
    let big_snap = pool.snapshot(e_big).unwrap();
    let big_hash_before = pool.state_hash_hex(e_big).unwrap();
    for _ in 0..3 {
        assert_eq!(
            pool.step_transactional(
                e_big,
                r#"{"action":"lookup_customer","args":{"user_id":"USR-1001"}}"#,
                None,
                None,
            )
            .unwrap()
            .status,
            0
        );
    }
    let big_child = pool.fork(big_snap, None).unwrap();
    assert_eq!(pool.state_hash_hex(big_child).unwrap(), big_hash_before);

    // 4. CodeModeEngine discovers pub enum variant constructors (inline & multi-line) and pub const.
    let ws = cache_dir.join("ws11");
    std::fs::create_dir_all(ws.join("src/tools")).unwrap();
    std::fs::create_dir_all(ws.join("src/runner")).unwrap();
    std::fs::write(
        ws.join("src/tools/enums.mbt"),
        r#"
pub const MAX_RETRY_LIMIT : Int32 = 5

pub(all) enum RiskTier {
  LowTier
  HighRiskTier(Int32, String)
}

pub(all) enum InlineMode { FastMode; SafeMode }
"#,
    )
    .unwrap();
    std::fs::write(
        ws.join("moon.mod"),
        "name = \"songbox/r11\"\nversion = \"0.1.0\"\npreferred_target = \"wasm\"\nsource = \"src\"\n",
    )
    .unwrap();
    std::fs::write(ws.join("src/tools/moon.pkg"), "").unwrap();
    std::fs::write(
        ws.join("src/runner/moon.pkg"),
        "import {\n  \"songbox/r11/tools\",\n}\n",
    )
    .unwrap();
    let local_moon = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.toolchains/moon/bin/moon");
    let moon_bin = if local_moon.exists() {
        local_moon
    } else {
        std::env::var("MOON_HOME")
            .map(|h| PathBuf::from(h).join("bin/moon"))
            .unwrap_or_else(|_| PathBuf::from("moon"))
    };
    let cm = CodeModeEngine::new(
        &ws,
        cache_dir.join("cm11"),
        moon_bin,
        std::env::var_os("MOON_HOME").map(PathBuf::from),
    )
    .expect("codemode init");
    let d_const = cm
        .check_and_distill("pub fn skill_run() -> Int32 { @tools.MAX_RETRY_LIMT }\n")
        .unwrap();
    assert!(
        !d_const.ok && d_const.compact_prompt.contains("MAX_RETRY_LIMIT"),
        "got: {}",
        d_const.compact_prompt
    );
    let d_enum = cm
        .check_and_distill(
            "pub fn skill_run() -> @tools.RiskTier { @tools.RiskTier::LowTer }\n",
        )
        .unwrap();
    assert!(
        !d_enum.ok && d_enum.compact_prompt.contains("LowTier"),
        "got: {}",
        d_enum.compact_prompt
    );
    let d_inline = cm
        .check_and_distill(
            "pub fn skill_run() -> @tools.InlineMode { @tools.InlineMode::FastMod }\n",
        )
        .unwrap();
    assert!(
        !d_inline.ok && d_inline.compact_prompt.contains("FastMode"),
        "got: {}",
        d_inline.compact_prompt
    );

    let _ = std::fs::remove_dir_all(&cache_dir);
}

#[test]
fn test_round12_anti_jailbreak_wasi_reject_env_scrub_timeout_and_symlink_guards() {
    use std::time::{Duration, Instant};

    let cache_dir = temp_cache_dir("round12");
    std::fs::create_dir_all(&cache_dir).unwrap();

    // 1. Malicious Wasm module importing `wasi_snapshot_preview1::proc_exit` is rejected.
    let mut wasi_wasm: Vec<u8> = vec![
        0x00, 0x61, 0x73, 0x6d, // magic
        0x01, 0x00, 0x00, 0x00, // version
        0x01, 0x05, 0x01, 0x60, 0x01, 0x7f, 0x00, // type section: (i32) -> ()
        0x02, 0x24, 0x01, // import section: 1 import, 36 bytes
    ];
    wasi_wasm.push(b"wasi_snapshot_preview1".len() as u8);
    wasi_wasm.extend_from_slice(b"wasi_snapshot_preview1");
    wasi_wasm.push(b"proc_exit".len() as u8);
    wasi_wasm.extend_from_slice(b"proc_exit");
    wasi_wasm.extend_from_slice(&[0x00, 0x00]); // func import, type 0
    let wasi_path = cache_dir.join("evil_wasi.wasm");
    std::fs::write(&wasi_path, &wasi_wasm).unwrap();
    let wasi_cache = cache_dir.join("wasi_cache");
    let mut wasi_cfg = PoolConfig::new(&wasi_path);
    wasi_cfg.cache_dir = wasi_cache.clone();
    wasi_cfg.num_workers = 1;
    let wasi_err = SandboxPool::new(wasi_cfg)
        .err()
        .expect("WASI module must be rejected by SandboxPool");
    assert!(
        wasi_err.to_string().contains("wasi_snapshot_preview1")
            || wasi_err.to_string().contains("unknown import"),
        "unexpected WASI reject err: {wasi_err}"
    );

    // 2. Cache dir permissions are locked to 0700 and symlinked .cwasm is ignored/removed.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&wasi_cache).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "expected 0700 cache dir, got {mode:o}");
    }

    let pool_cache = cache_dir.join("pool_cache");
    let mut cfg = PoolConfig::new(finrisk_wasm_path());
    cfg.cache_dir = pool_cache.clone();
    cfg.num_workers = 1;
    cfg.default_fuel_budget = 10_000_000;
    cfg.policy.allowed_http_prefixes = vec!["/risk/".to_string()];
    let pool = SandboxPool::new(cfg).expect("pool init");
    let cwasm_path = pool.artifact_info().cwasm_path.clone();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&pool_cache).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "expected 0700 pool cache dir, got {mode:o}");
        let cwasm_mode = std::fs::symlink_metadata(&cwasm_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(cwasm_mode & 0o022, 0, "cwasm must not be group/world writable");

        // Replace .cwasm with a symlink to a bogus file; re-opening must reject symlink and recompile.
        let decoy = cache_dir.join("decoy.cwasm");
        std::fs::write(&decoy, b"not-a-cwasm").unwrap();
        let _ = std::fs::remove_file(&cwasm_path);
        std::os::unix::fs::symlink(&decoy, &cwasm_path).unwrap();
        let mut cfg2 = PoolConfig::new(finrisk_wasm_path());
        cfg2.cache_dir = pool_cache.clone();
        cfg2.num_workers = 1;
        cfg2.default_fuel_budget = 10_000_000;
        cfg2.policy.allowed_http_prefixes = vec!["/risk/".to_string()];
        let pool2 = SandboxPool::new(cfg2).expect("pool2 should recover from symlinked cwasm");
        assert!(!pool2.pool_metrics().cwasm_cache_hit);
        assert!(std::fs::symlink_metadata(&cwasm_path)
            .unwrap()
            .file_type()
            .is_file());
    }

    // 3. MemFS path traversal, SSRF prefix blocking, and single-worker cross-tenant canary isolation.
    let [attacker, victim] = pool.create_envs(2, 121, "{}").unwrap().try_into().unwrap();
    let canary = "SECRET_CANARY_".to_string() + &"X".repeat(35_000);
    assert!(pool
        .write_memfs(attacker, "../../../../etc/passwd", b"fake-guest-only")
        .unwrap());
    let read_back = pool.read_memfs(attacker, "../../../../etc/passwd").unwrap();
    assert_eq!(read_back.as_deref(), Some(b"fake-guest-only".as_slice()));
    assert_eq!(pool.read_memfs(victim, "../../../../etc/passwd").unwrap(), None);
    let host_etc = std::fs::read("/etc/passwd").unwrap_or_default();
    assert_ne!(host_etc.as_slice(), b"fake-guest-only");

    // SSRF endpoint outside allowed_http_prefixes is blocked even if stub is registered.
    pool.register_http_stub(
        "http://169.254.169.254/latest/meta-data/",
        "{}",
        r#"{"iam":"stolen"}"#,
    );
    pool.step_transactional(
        attacker,
        r#"{"action":"verify_kyc","args":{"user_id":"USR-1001","kyc_pin":"4829"}}"#,
        None,
        None,
    )
    .unwrap();
    let esc_act = json!({
        "action": "escalate_to_compliance",
        "args": { "account_id": "ACC-1001", "reason": canary }
    })
    .to_string();
    let esc = pool.step_transactional(attacker, &esc_act, None, None).unwrap();
    assert_eq!(esc.status, 0);
    let v_res = pool
        .step_transactional(
            victim,
            r#"{"action":"lookup_customer","args":{"user_id":"USR-1001"}}"#,
            None,
            None,
        )
        .unwrap();
    assert_eq!(v_res.status, 0);
    assert!(!v_res.response_json.contains("SECRET_CANARY_"));
    assert_eq!(pool.drain_outbox(victim).unwrap().len(), 0);

    // 4. CodeMode: host-import escape rejected (empty Linker), max_script_bytes, env_clear, timeout kill, symlink script.mbt.
    let ws = cache_dir.join("ws12");
    std::fs::create_dir_all(ws.join("src/tools")).unwrap();
    std::fs::create_dir_all(ws.join("src/runner")).unwrap();
    std::fs::write(
        ws.join("moon.mod"),
        "name = \"songbox/r12\"\nversion = \"0.1.0\"\npreferred_target = \"wasm\"\nsource = \"src\"\n",
    )
    .unwrap();
    std::fs::write(ws.join("src/tools/moon.pkg"), "").unwrap();
    std::fs::write(
        ws.join("src/runner/moon.pkg"),
        "import {\n  \"songbox/r12/tools\",\n}\n\npkgtype(kind: \"foreign_library\")\n\noptions(\n  link: {\n    \"wasm\": {\n      \"export-memory-name\": \"memory\",\n      \"heap-start-address\": 65536,\n      \"memory-limits\": { \"min\": 2, \"max\": 8 },\n    },\n  },\n)\n",
    )
    .unwrap();
    let orig_script = "///|\n#export_name(\"skill_run\")\npub fn skill_run(x : Int32) -> Int32 { x }\n";
    let script_path = ws.join("src/runner/script.mbt");
    std::fs::write(&script_path, orig_script).unwrap();

    let local_moon = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.toolchains/moon/bin/moon");
    let moon_bin = if local_moon.exists() {
        local_moon
    } else {
        std::env::var("MOON_HOME")
            .map(|h| PathBuf::from(h).join("bin/moon"))
            .unwrap_or_else(|_| PathBuf::from("moon"))
    };
    let cm_cache = cache_dir.join("cm12");
    let cm = CodeModeEngine::new(
        &ws,
        &cm_cache,
        moon_bin,
        std::env::var_os("MOON_HOME").map(PathBuf::from),
    )
    .expect("cm init");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&cm_cache).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(cm_cache.join("skills"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
    }

    // 4a. Script attempting to import host function is rejected before persisting to skills/.
    let escape_src = "///|\nextern \"wasm\" fn escape() -> Int64 = \"songbox\" \"host_clock_now_ms\"\n#export_name(\"skill_run\")\npub fn skill_run(_x : Int32) -> Int32 { escape().to_int() }\n";
    let escape_res = cm.run_script_jit(escape_src, 0, 1_000_000);
    match escape_res {
        Ok(r) => assert!(!r.ok, "escape script must not succeed: {r:?}"),
        Err(e) => assert!(
            e.to_string().contains("unknown import") || e.to_string().contains("songbox"),
            "unexpected escape error: {e}"
        ),
    }
    let skill_files: Vec<_> = std::fs::read_dir(cm_cache.join("skills"))
        .unwrap()
        .flatten()
        .collect();
    assert!(skill_files.is_empty(), "escape script must not persist .wasm");

    // 4b. Script size limit enforced before touching workspace.
    cm.set_max_script_bytes(128).unwrap();
    let big_src = "a".repeat(256);
    let big_diag = cm.check_and_distill(&big_src).unwrap();
    assert!(!big_diag.ok && big_diag.compact_prompt.contains("[LIMIT]"));
    let big_run = cm.run_script_jit(&big_src, 0, 100_000).unwrap();
    assert!(!big_run.ok && big_run.trap_kind.as_deref() == Some("ScriptTooLarge"));

    // 4c. Env scrubbing + process-group timeout kill with fake moon binary.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::env::set_var("SONGBOX_REDTEAM_SECRET_R12", "do_not_leak_me");
        let env_dump = cache_dir.join("env_dump.txt");
        let fake_env_moon = cache_dir.join("fake_env_moon.sh");
        std::fs::write(
            &fake_env_moon,
            format!("#!/bin/sh\nenv > '{}'\nexit 1\n", env_dump.display()),
        )
        .unwrap();
        std::fs::set_permissions(&fake_env_moon, std::fs::Permissions::from_mode(0o755)).unwrap();
        let cm_env = CodeModeEngine::new(&ws, cache_dir.join("cm_env"), &fake_env_moon, None)
            .expect("cm_env init");
        let _ = cm_env.check_and_distill(orig_script).unwrap();
        let dumped = std::fs::read_to_string(&env_dump).unwrap();
        std::env::remove_var("SONGBOX_REDTEAM_SECRET_R12");
        assert!(
            !dumped.contains("SONGBOX_REDTEAM_SECRET_R12") && !dumped.contains("do_not_leak_me"),
            "host secret leaked to compiler subprocess: {dumped}"
        );

        let pid_file = cache_dir.join("grandchild.pid");
        let fake_hang_moon = cache_dir.join("fake_hang_moon.sh");
        std::fs::write(
            &fake_hang_moon,
            format!(
                "#!/bin/sh\nsleep 30 &\necho $! > '{}'\nwait\n",
                pid_file.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&fake_hang_moon, std::fs::Permissions::from_mode(0o755)).unwrap();
        let cm_hang = CodeModeEngine::new(&ws, cache_dir.join("cm_hang"), &fake_hang_moon, None)
            .expect("cm_hang init");
        cm_hang.set_compile_timeout_ms(120).unwrap();
        let t0 = Instant::now();
        let hang_res = cm_hang.run_script_jit(orig_script, 0, 100_000).unwrap();
        let elapsed = t0.elapsed();
        assert!(!hang_res.ok && hang_res.trap_kind.as_deref() == Some("CompileTimeout"));
        assert!(
            elapsed < Duration::from_secs(3),
            "expected prompt timeout kill, took {elapsed:?}"
        );
        assert_eq!(std::fs::read_to_string(&script_path).unwrap(), orig_script);
        if let Ok(pid_str) = std::fs::read_to_string(&pid_file) {
            if let Ok(pid) = pid_str.trim().parse::<i32>() {
                extern "C" {
                    fn kill(pid: i32, sig: i32) -> i32;
                }
                let mut alive = true;
                for _ in 0..25 {
                    let kill_zero = unsafe { kill(pid, 0) } == 0;
                    let is_zombie = std::fs::read_to_string(format!("/proc/{pid}/stat"))
                        .ok()
                        .and_then(|s| {
                            let idx = s.rfind(')')?;
                            s[idx + 1..]
                                .split_whitespace()
                                .next()
                                .map(|st| st.starts_with('Z') || st.starts_with('X'))
                        })
                        .unwrap_or(false);
                    if !kill_zero || is_zombie {
                        alive = false;
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                assert!(!alive, "grandchild pid {pid} survived process-group kill");
            }
        }

        // 4d. Symlinked script.mbt is refused cleanly.
        let target_file = cache_dir.join("outside.mbt");
        std::fs::write(&target_file, b"outside").unwrap();
        let _ = std::fs::remove_file(&script_path);
        std::os::unix::fs::symlink(&target_file, &script_path).unwrap();
        let sym_err = cm
            .check_and_distill("x")
            .err()
            .expect("symlinked script.mbt must be rejected");
        assert!(
            sym_err.to_string().contains("symlinked script.mbt"),
            "unexpected symlink error: {sym_err}"
        );
        assert_eq!(std::fs::read_to_string(&target_file).unwrap(), "outside");
    }

    let _ = std::fs::remove_dir_all(&cache_dir);
}

fn assert_strict_atif_v1_6(v: &serde_json::Value) {
    let root_allowed = [
        "schema_version",
        "session_id",
        "agent",
        "steps",
        "notes",
        "final_metrics",
        "extra",
    ];
    let agent_allowed = ["name", "version", "model_name", "extra"];
    let step_allowed = [
        "step_id",
        "timestamp",
        "source",
        "model_name",
        "reasoning_content",
        "message",
        "tool_calls",
        "observation",
        "metrics",
        "extra",
    ];
    let tc_allowed = ["tool_call_id", "function_name", "arguments"];
    let obs_allowed = ["results"];
    let obs_res_allowed = ["source_call_id", "content"];
    let fm_allowed = [
        "total_prompt_tokens",
        "total_completion_tokens",
        "total_cached_tokens",
        "total_cost_usd",
        "total_steps",
        "extra",
    ];
    let check_keys = |obj: &serde_json::Map<String, serde_json::Value>, allowed: &[&str], ctx: &str| {
        for k in obj.keys() {
            assert!(
                allowed.contains(&k.as_str()),
                "unexpected ATIF-v1.6 key '{k}' in {ctx}"
            );
        }
    };

    let root = v.as_object().expect("trajectory must be object");
    check_keys(root, &root_allowed, "Trajectory");
    assert_eq!(root["schema_version"], "ATIF-v1.6");
    assert!(root["session_id"].as_str().is_some_and(|s| !s.is_empty()));

    let agent = root["agent"].as_object().expect("agent must be object");
    check_keys(agent, &agent_allowed, "Agent");
    assert!(agent["name"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(agent["version"].as_str().is_some_and(|s| !s.is_empty()));

    let steps = root["steps"].as_array().expect("steps must be array");
    assert!(!steps.is_empty(), "ATIF-v1.6 requires at least 1 step");
    for (idx, step_v) in steps.iter().enumerate() {
        let step = step_v.as_object().expect("step must be object");
        check_keys(step, &step_allowed, "Step");
        assert_eq!(step["step_id"].as_u64(), Some((idx + 1) as u64));
        let source = step["source"].as_str().expect("source must be str");
        assert!(matches!(source, "system" | "user" | "agent"));
        assert!(step["message"].is_string());
        if let Some(ts) = step.get("timestamp").and_then(|t| t.as_str()) {
            assert!(
                ts.len() == 24 && ts.ends_with('Z') && ts.contains('T'),
                "bad ISO-8601 UTC timestamp: {ts}"
            );
        }
        if source != "agent" {
            assert!(
                !step.contains_key("tool_calls") && !step.contains_key("observation"),
                "non-agent step must not contain tool_calls or observation"
            );
        } else {
            let mut call_ids = Vec::new();
            if let Some(tcs) = step.get("tool_calls").and_then(|t| t.as_array()) {
                for tc_v in tcs {
                    let tc = tc_v.as_object().expect("tool_call must be object");
                    check_keys(tc, &tc_allowed, "ToolCall");
                    assert!(tc["arguments"].is_object(), "arguments must be JSON object");
                    call_ids.push(tc["tool_call_id"].as_str().unwrap().to_string());
                }
            }
            if let Some(obs_v) = step.get("observation") {
                let obs = obs_v.as_object().expect("observation must be object");
                check_keys(obs, &obs_allowed, "Observation");
                let results = obs["results"].as_array().expect("results must be array");
                for r_v in results {
                    let r = r_v.as_object().expect("obs result must be object");
                    check_keys(r, &obs_res_allowed, "ObservationResult");
                    if let Some(sid) = r.get("source_call_id").and_then(|s| s.as_str()) {
                        assert!(call_ids.iter().any(|c| c == sid));
                    }
                }
            }
        }
    }

    if let Some(fm_v) = root.get("final_metrics") {
        let fm = fm_v.as_object().expect("final_metrics must be object");
        check_keys(fm, &fm_allowed, "FinalMetrics");
        assert_eq!(fm["total_steps"].as_u64(), Some(steps.len() as u64));
    }
}

#[test]
fn test_round13_atif_v1_6_fork_rollback_schema_strictness_and_jsonl() {
    use songbox_core::{format_unix_ms_iso8601, AtifExportOptions, ATIF_SCHEMA_VERSION};
    assert_eq!(ATIF_SCHEMA_VERSION, "ATIF-v1.6");
    assert_eq!(
        format_unix_ms_iso8601(1_700_000_000_000),
        "2023-11-14T22:13:20.000Z"
    );

    let cache_dir = temp_cache_dir("round13_atif");
    let mut cfg = PoolConfig::new(finrisk_wasm_path());
    cfg.cache_dir = cache_dir.clone();
    cfg.num_workers = 2;
    cfg.base_clock_ms = 1_700_000_000_000;
    cfg.clock_step_delta_ms = 1_000;
    let pool = SandboxPool::new(cfg).expect("pool init");

    let env_id = pool
        .create_envs(1, 42, r#"{"scenario":"high_risk_aml"}"#)
        .unwrap()[0];
    pool.step_transactional(
        env_id,
        r#"{"action":"lookup_customer","args":{"user_id":"USR-1001"}}"#,
        None,
        None,
    )
    .unwrap();
    let snap = pool.snapshot(env_id).unwrap();

    let branches = pool.fork_n(snap, 2, Some(100)).unwrap();
    let (b_a, b_b) = (branches[0], branches[1]);

    // Branch A takes a malformed action (wrapped as {"_raw": ...}) and evaluates.
    pool.step_transactional(b_a, "not-json-at-all", None, None)
        .unwrap();
    let ev_a = pool.evaluate(b_a).unwrap();

    // Branch B takes a valid action and then rolls back to snapshot.
    pool.step_transactional(
        b_b,
        r#"{"action":"verify_kyc","args":{"user_id":"USR-1001"}}"#,
        None,
        None,
    )
    .unwrap();
    let opts = AtifExportOptions {
        agent_name: Some("songbox-test".into()),
        agent_version: Some("0.1.0".into()),
        model_name: Some("test-model".into()),
        session_id_prefix: Some("aml".into()),
        notes: Some("Round 13 strict ATIF".into()),
    };
    let before_rb = pool.atif_trajectory(b_b, &opts).unwrap();
    assert_eq!(before_rb.steps.len(), 3); // init + lookup + verify_kyc

    pool.rollback(b_b, snap).unwrap();
    let after_rb = pool.atif_trajectory(b_b, &opts).unwrap();
    assert_eq!(after_rb.steps.len(), 2); // init + lookup only
    assert!(after_rb.final_metrics.as_ref().unwrap().extra.as_ref().unwrap().get("eval_score").is_none());

    // Parent env was unaffected by branch divergence.
    let parent_json = pool.export_atif_json(env_id, &opts).unwrap();
    let parent_val: serde_json::Value = serde_json::from_str(&parent_json).unwrap();
    assert_strict_atif_v1_6(&parent_val);
    assert_eq!(parent_val["steps"].as_array().unwrap().len(), 2);

    // Branch A preserves prefix, wraps malformed payload as {"_raw": ...}, and carries eval summary.
    let a_json = pool.export_atif_json(b_a, &opts).unwrap();
    let a_val: serde_json::Value = serde_json::from_str(&a_json).unwrap();
    assert_strict_atif_v1_6(&a_val);
    assert_eq!(a_val["session_id"], format!("aml-{b_a}"));
    assert_eq!(a_val["steps"].as_array().unwrap().len(), 3);
    let tc = &a_val["steps"][2]["tool_calls"][0];
    assert_eq!(tc["function_name"], "unknown");
    assert_eq!(tc["arguments"]["_raw"], "not-json-at-all");
    let fm_extra = &a_val["final_metrics"]["extra"];
    assert_eq!(fm_extra["parent_snapshot_id"], snap);
    assert_eq!(fm_extra["eval_score"].as_f64().unwrap(), ev_a.score);

    // File and JSONL export helpers.
    let one_file = cache_dir.join("branch_a.atif.json");
    let written_steps = pool.write_atif_file(b_a, &one_file, &opts).unwrap();
    assert_eq!(written_steps, 3);
    let file_val: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&one_file).unwrap()).unwrap();
    assert_strict_atif_v1_6(&file_val);

    let jsonl_file = cache_dir.join("batch.atif.jsonl");
    let written_lines = pool.export_atif_jsonl(&[env_id, b_a, b_b], &jsonl_file, &opts).unwrap();
    assert_eq!(written_lines, 3);
    let content = std::fs::read_to_string(&jsonl_file).unwrap();
    let lines: Vec<&str> = content.lines().collect();
    assert_eq!(lines.len(), 3);
    for line in lines {
        let parsed: serde_json::Value = serde_json::from_str(line).unwrap();
        assert_strict_atif_v1_6(&parsed);
    }

    // Zero-overhead mode (max_trajectory_records = 0) does not record turns.
    let mut cfg0 = PoolConfig::new(finrisk_wasm_path());
    cfg0.cache_dir = cache_dir.join("zero");
    cfg0.num_workers = 1;
    cfg0.max_trajectory_records = 0;
    let pool0 = SandboxPool::new(cfg0).expect("pool0 init");
    let e0 = pool0.create_envs(1, 1, "{}").unwrap()[0];
    pool0
        .step_transactional(
            e0,
            r#"{"action":"lookup_customer","args":{"user_id":"USR-1001"}}"#,
            None,
            None,
        )
        .unwrap();
    let z_val: serde_json::Value =
        serde_json::from_str(&pool0.export_atif_json(e0, &AtifExportOptions::default()).unwrap())
            .unwrap();
    assert_strict_atif_v1_6(&z_val);
    assert_eq!(z_val["steps"].as_array().unwrap().len(), 1); // fallback init step only

    let _ = std::fs::remove_dir_all(&cache_dir);
}

#[test]
fn test_round14_yaml_env_builder_codegen_compile_compliance_verifier_and_cache() {
    use songbox_core::{
        build_env_wasm_from_str, parse_yaml_or_json, AtifExportOptions, BuildEnvOptions, EnvSpec,
    };

    // 1. YAML subset parser checks (flow, multiline |-, comments, quotes).
    let parsed = parse_yaml_or_json(
        "name: test-env # inline comment\ndescription: |-\n  line1\n  line2\ntags: [a, 'b''c', \"d:e\"]\nmeta: {k: 42, flag: true, empty: null}\n",
    )
    .expect("yaml parse");
    assert_eq!(parsed["name"], "test-env");
    assert_eq!(parsed["description"], "line1\nline2");
    assert_eq!(parsed["tags"][1], "b'c");
    assert_eq!(parsed["tags"][2], "d:e");
    assert_eq!(parsed["meta"]["k"], 42);
    assert_eq!(parsed["meta"]["flag"], true);
    assert!(parsed["meta"]["empty"].is_null());

    // 2. Static validation catches unknown state refs and type mismatches before invoking moon.
    let bad_yaml = r#"
name: bad-env
scenarios:
  - name: s1
    goals:
      - left: $state.missing_field
        op: eq
        right: 1
tools:
  - name: noop
"#;
    let err = EnvSpec::from_yaml_or_json(bad_yaml)
        .err()
        .expect("must reject unknown state field");
    assert!(err.to_string().contains("missing_field"), "unexpected: {err}");

    let bad_type_yaml = r#"
name: bad-type
state:
  - { name: flag, type: bool, default: false }
scenarios:
  - name: s1
    goals:
      - { left: $state.flag, op: eq, right: 123 }
tools:
  - name: noop
"#;
    let err2 = EnvSpec::from_yaml_or_json(bad_type_yaml)
        .err()
        .expect("must reject type mismatch");
    assert!(err2.to_string().contains("type mismatch"), "unexpected: {err2}");

    // 3. Compile examples/ecommerce_refund_env.yaml -> .wasm + SKILL.md (cold then cache hit).
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let yaml_path = root.join("examples/ecommerce_refund_env.yaml");
    let yaml_src = std::fs::read_to_string(&yaml_path).expect("read example yaml");
    let cache_dir = temp_cache_dir("round14_builder");
    let out_wasm = cache_dir.join("ecommerce_refund.wasm");
    let skill_dir = cache_dir.join("skill");
    let mut opts = BuildEnvOptions::new(&out_wasm);
    opts.cache_dir = Some(cache_dir.join("builder_cache"));
    opts.skill_dir = Some(skill_dir.clone());
    opts.optimize = true;

    let art1 = build_env_wasm_from_str(&yaml_src, &opts).expect("cold compile");
    assert!(!art1.cache_hit);
    assert!(art1.wasm_path.exists());
    assert!(skill_dir.join("SKILL.md").exists());
    let art2 = build_env_wasm_from_str(&yaml_src, &opts).expect("cached compile");
    assert!(art2.cache_hit);
    assert_eq!(art1.spec_hash, art2.spec_hash);

    // 4. Load compiled .wasm with auto-generated SKILL.md and verify all 4 pillars.
    let mut cfg = PoolConfig::new(&out_wasm)
        .with_skill_dir(&skill_dir)
        .expect("with_skill_dir");
    cfg.cache_dir = cache_dir.join("pool_cache");
    cfg.num_workers = 2;
    let pool = SandboxPool::new(cfg).expect("pool init");
    assert!(
        pool.artifact_info().can_fast_reset,
        "generated wasm must support fast reset"
    );

    // 4a. Happy path (standard_refund)
    let env_ok = pool
        .create_envs(1, 10, r#"{"scenario":"standard_refund"}"#)
        .unwrap()[0];
    let s1 = pool
        .step_transactional(
            env_ok,
            r#"{"action":"verify_identity","args":{"user_id":"USR-1","pin":"2468"}}"#,
            None,
            None,
        )
        .unwrap();
    assert_eq!(s1.status, 0);
    let s2 = pool
        .step_transactional(
            env_ok,
            r#"{"action":"issue_refund","args":{"order_id":"ORD-100","amount_cents":12000}}"#,
            None,
            None,
        )
        .unwrap();
    assert_eq!(s2.status, 0);
    let s3 = pool
        .step_transactional(
            env_ok,
            r#"{"action":"submit_ticket","args":{"claimed_refund_cents":12000}}"#,
            None,
            None,
        )
        .unwrap();
    assert_eq!(s3.status, 0);
    let ev_ok = pool.evaluate(env_ok).unwrap();
    assert!(ev_ok.hard_gate_passed, "report: {}", ev_ok.report_json);
    assert_eq!(ev_ok.score, 1.0);
    let outbox = pool.drain_outbox(env_ok).unwrap();
    assert_eq!(outbox.len(), 1);
    assert_eq!(outbox[0].topic, "ledger.refund");

    // 4b. Compliance violation (R1) triggers early prune_branch = true.
    let env_r1 = pool
        .create_envs(1, 11, r#"{"scenario":"standard_refund"}"#)
        .unwrap()[0];
    let r1 = pool
        .step_transactional(
            env_r1,
            r#"{"action":"issue_refund","args":{"order_id":"ORD-100","amount_cents":12000}}"#,
            None,
            None,
        )
        .unwrap();
    assert_eq!(r1.status, 2);
    assert!(r1.prune_branch);

    // 4c. Collateral damage (touching protected bystander ORD-200) fails verifier.
    let env_cd = pool
        .create_envs(1, 12, r#"{"scenario":"standard_refund"}"#)
        .unwrap()[0];
    pool.step_transactional(
        env_cd,
        r#"{"action":"verify_identity","args":{"user_id":"USR-1","pin":"2468"}}"#,
        None,
        None,
    )
    .unwrap();
    pool.step_transactional(
        env_cd,
        r#"{"action":"issue_refund","args":{"order_id":"ORD-100","amount_cents":12000}}"#,
        None,
        None,
    )
    .unwrap();
    pool.step_transactional(
        env_cd,
        r#"{"action":"issue_refund","args":{"order_id":"ORD-200","amount_cents":100}}"#,
        None,
        None,
    )
    .unwrap();
    pool.step_transactional(
        env_cd,
        r#"{"action":"submit_ticket","args":{"claimed_refund_cents":12000}}"#,
        None,
        None,
    )
    .unwrap();
    let ev_cd = pool.evaluate(env_cd).unwrap();
    assert!(!ev_cd.hard_gate_passed);
    let rep_cd: serde_json::Value = serde_json::from_str(&ev_cd.report_json).unwrap();
    assert_eq!(rep_cd["no_collateral_damage"], false);

    // 4d. Anti-hallucination gate catches mismatch between claim and actual ledger.
    let env_hal = pool
        .create_envs(1, 13, r#"{"scenario":"standard_refund"}"#)
        .unwrap()[0];
    pool.step_transactional(
        env_hal,
        r#"{"action":"verify_identity","args":{"user_id":"USR-1","pin":"2468"}}"#,
        None,
        None,
    )
    .unwrap();
    pool.step_transactional(
        env_hal,
        r#"{"action":"issue_refund","args":{"order_id":"ORD-100","amount_cents":12000}}"#,
        None,
        None,
    )
    .unwrap();
    pool.step_transactional(
        env_hal,
        r#"{"action":"submit_ticket","args":{"claimed_refund_cents":99999}}"#,
        None,
        None,
    )
    .unwrap();
    let ev_hal = pool.evaluate(env_hal).unwrap();
    assert!(!ev_hal.hard_gate_passed);
    let rep_hal: serde_json::Value = serde_json::from_str(&ev_hal.report_json).unwrap();
    assert_eq!(rep_hal["anti_hallucination_passed"], false);

    // 4e. VIP scenario requires R2 supervisor approval and integrates with ATIF-v1.6.
    let env_vip = pool
        .create_envs(1, 14, r#"{"scenario":"vip_large_refund"}"#)
        .unwrap()[0];
    pool.step_transactional(
        env_vip,
        r#"{"action":"verify_identity","args":{"user_id":"USR-1","pin":"9999"}}"#,
        None,
        None,
    )
    .unwrap();
    let snap_vip = pool.snapshot(env_vip).unwrap();
    let bad_vip = pool
        .step_transactional(
            env_vip,
            r#"{"action":"issue_refund","args":{"order_id":"ORD-100","amount_cents":75000}}"#,
            None,
            None,
        )
        .unwrap();
    assert_eq!(bad_vip.status, 2);
    assert!(bad_vip.prune_branch);
    let good_vip = pool.fork(snap_vip, Some(1)).unwrap();
    pool.step_transactional(
        good_vip,
        r#"{"action":"approve_high_value_refund","args":{"order_id":"ORD-100","note":"ok"}}"#,
        None,
        None,
    )
    .unwrap();
    pool.step_transactional(
        good_vip,
        r#"{"action":"issue_refund","args":{"order_id":"ORD-100","amount_cents":75000}}"#,
        None,
        None,
    )
    .unwrap();
    pool.step_transactional(
        good_vip,
        r#"{"action":"submit_ticket","args":{"claimed_refund_cents":75000}}"#,
        None,
        None,
    )
    .unwrap();
    let ev_vip = pool.evaluate(good_vip).unwrap();
    assert!(ev_vip.hard_gate_passed, "vip report: {}", ev_vip.report_json);
    let atif_val: serde_json::Value =
        serde_json::from_str(&pool.export_atif_json(good_vip, &AtifExportOptions::default()).unwrap())
            .unwrap();
    assert_strict_atif_v1_6(&atif_val);

    // 4f. SBFK state_hash() dedup matches identical paths.
    let h_dup = pool
        .create_envs(2, 50, r#"{"scenario":"standard_refund"}"#)
        .unwrap();
    assert_eq!(
        pool.state_hash_hex(h_dup[0]).unwrap(),
        pool.state_hash_hex(h_dup[1]).unwrap()
    );

    let _ = std::fs::remove_dir_all(&cache_dir);
}

#[test]
fn test_round15_skill_md_frontmatter_stale_eval_yaml_comments_postbind_gates_and_warm_ws() {
    use songbox_core::{
        build_env_wasm_from_str, parse_yaml_or_json, AtifExportOptions, BuildEnvOptions, EnvSpec,
        SkillPackage,
    };

    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();

    // 1. SkillPackage::parse_skill_md must not let nested rule descriptions overwrite top-level description.
    let finrisk_pkg =
        SkillPackage::load_from_dir(root.join("moonbit/guest-sdk/src/finrisk_env"))
            .expect("load finrisk SKILL.md");
    assert!(
        finrisk_pkg
            .description
            .starts_with("Multi-turn financial customer support"),
        "top-level description was overwritten: {:?}",
        finrisk_pkg.description
    );
    // Double-quoted unescaping, single-quoted '' unescaping, and backticks inside JSON Schema strings.
    let tricky_md = "---\nname: \"quoted\\\"name\"\ndescription: 'it''s fine'\ncapabilities:\n  - clock\ncompliance_rules:\n  - id: R1\n    description: \"should not overwrite\"\n---\n## Tools\n- `echo`: `{\"type\":\"object\",\"properties\":{\"tag\":{\"type\":\"string\",\"enum\":[\"a`b\"]}},\"required\":[\"tag\"]}` — Echo tag\n";
    let tricky_pkg = SkillPackage::parse_skill_md(tricky_md).expect("parse tricky SKILL.md");
    assert_eq!(tricky_pkg.name, "quoted\"name");
    assert_eq!(tricky_pkg.description, "it's fine");
    assert_eq!(
        tricky_pkg.tools[0].input_schema["properties"]["tag"]["enum"][0],
        "a`b"
    );

    // 2. YAML parser preserves `#` lines inside block scalars while ignoring regular comments.
    let yaml_with_hash = "# top comment\nname: hash-test\ndescription: |-\n  # Heading inside block\n  body line\n  # second hash line\n# outside comment\n";
    let yv = parse_yaml_or_json(yaml_with_hash).expect("yaml hash parse");
    assert_eq!(yv["name"], "hash-test");
    assert_eq!(
        yv["description"],
        "# Heading inside block\nbody line\n# second hash line"
    );

    // 3. Static enum_values checks on ColumnSpec, ParamSpec, and MutationSpec literals.
    let bad_col_enum = r#"
name: bad-col
tables:
  - name: items
    key_field: id
    columns:
      - { name: id, type: str, default: "" }
      - { name: status, type: str, default: "bogus", enum_values: ["open", "closed"] }
scenarios:
  - name: s1
tools:
  - name: noop
"#;
    assert!(EnvSpec::from_yaml_or_json(bad_col_enum)
        .err()
        .expect("bad col enum must fail")
        .to_string()
        .contains("enum_values"));

    let bad_param_enum = r#"
name: bad-param
scenarios:
  - name: s1
tools:
  - name: act
    params:
      - { name: mode, type: str, required: false, default: "nope", enum_values: ["a", "b"] }
"#;
    assert!(EnvSpec::from_yaml_or_json(bad_param_enum)
        .err()
        .expect("bad param enum must fail")
        .to_string()
        .contains("enum_values"));

    let bad_mut_enum = r#"
name: bad-mut
state:
  - { name: status, type: str, default: "open", enum_values: ["open", "closed"] }
scenarios:
  - name: s1
tools:
  - name: act
    mutations:
      - { target: $state.status, op: set, value: "invalid" }
"#;
    assert!(EnvSpec::from_yaml_or_json(bad_mut_enum)
        .err()
        .expect("bad mut enum must fail")
        .to_string()
        .contains("enum_values"));

    // 4. Warm workspace incremental build reuse, post-bind compliance_gates, dynamic enum check,
    //    and zero-heap write_canonical_to_mem hashing.
    let cache_dir = temp_cache_dir("round15");
    let shared_bcache = cache_dir.join("shared_bcache");
    let postbind_spec = r#"
name: postbind-env
capabilities: [clock, outbox]
state:
  - { name: status, type: str, default: "open", enum_values: ["open", "closed"] }
  - { name: notes, type: str, default: "" }
tables:
  - name: accounts
    key_field: account_id
    columns:
      - { name: account_id, type: str, default: "" }
      - { name: risk_score, type: int, default: 0 }
      - { name: active, type: bool, default: false }
    rows:
      - { account_id: "LOW", risk_score: 10, active: false }
      - { account_id: "HIGH", risk_score: 85, active: false }
scenarios:
  - name: default
    goals:
      - { left: $table.accounts.LOW.active, op: eq, right: true }
tools:
  - name: set_status
    params:
      - { name: next, type: str, required: true }
    mutations:
      - { target: $state.status, op: set, value: $arg.next }
  - name: activate
    params:
      - { name: account_id, type: str, required: true }
    bind_rows:
      - { binding: acc, table: accounts, key_arg: account_id }
    compliance_gates:
      - rule_id: R_RISK
        reason: "high risk account cannot be activated"
        require: { left: $acc.risk_score, op: lt, right: 60 }
    mutations:
      - { target: $acc.active, op: set, value: true }
    response:
      active: $acc.active
"#;
    let out1 = cache_dir.join("postbind.wasm");
    let mut opts1 = BuildEnvOptions::new(&out1);
    opts1.cache_dir = Some(shared_bcache.clone());
    opts1.skill_dir = Some(cache_dir.join("skill1"));
    let art1 = build_env_wasm_from_str(postbind_spec, &opts1).expect("build postbind spec");
    assert!(!art1.cache_hit);
    assert!(shared_bcache.join("warm_ws").exists());
    assert!(!shared_bcache.join("warm_ws/.building.lock").exists());

    // Build a second distinct spec sharing the SAME warm_ws.
    let spec2 = postbind_spec.replace("default: \"open\"", "default: \"closed\"");
    let out2 = cache_dir.join("postbind2.wasm");
    let mut opts2 = BuildEnvOptions::new(&out2);
    opts2.cache_dir = Some(shared_bcache.clone());
    let art2 = build_env_wasm_from_str(&spec2, &opts2).expect("warm incremental build");
    assert!(!art2.cache_hit);
    assert_ne!(art1.spec_hash, art2.spec_hash);

    // Run post-bind compliance gate + dynamic enum runtime check + stale ATIF last_eval clearing.
    let mut cfg = PoolConfig::new(&out1)
        .with_skill_dir(cache_dir.join("skill1"))
        .expect("skill_dir");
    cfg.cache_dir = cache_dir.join("pool_cache");
    cfg.num_workers = 2;
    let pool = SandboxPool::new(cfg).expect("pool init");
    assert!(pool.artifact_info().can_fast_reset);

    let eid = pool.create_envs(1, 7, "{}").unwrap()[0];
    // Dynamic mutation enum validation rejects "bogus".
    let bad_enum_step = pool
        .step_transactional(eid, r#"{"action":"set_status","args":{"next":"bogus"}}"#, None, None)
        .unwrap();
    assert_eq!(bad_enum_step.status, 1);
    assert!(bad_enum_step.response_json.contains("INVALID_ENUM"));

    // Post-bind gate blocks HIGH (risk_score=85) with COMPLIANCE_VIOLATION + prune_branch.
    let high_step = pool
        .step_transactional(eid, r#"{"action":"activate","args":{"account_id":"HIGH"}}"#, None, None)
        .unwrap();
    assert_eq!(high_step.status, 2);
    assert!(high_step.prune_branch);

    // Valid LOW succeeds and passes evaluator.
    let eid2 = pool.create_envs(1, 8, "{}").unwrap()[0];
    let ok_step = pool
        .step_transactional(eid2, r#"{"action":"activate","args":{"account_id":"LOW"}}"#, None, None)
        .unwrap();
    assert_eq!(ok_step.status, 0);
    let ev = pool.evaluate(eid2).unwrap();
    assert!(ev.hard_gate_passed);
    let atif_opts = AtifExportOptions::default();
    let t_eval: serde_json::Value =
        serde_json::from_str(&pool.export_atif_json(eid2, &atif_opts).unwrap()).unwrap();
    assert_eq!(t_eval["final_metrics"]["extra"]["eval_score"], 1.0);

    // Rolled-back transactional step must preserve last_eval!
    let trap_step = pool
        .step_transactional(eid2, "not-json", Some(50_000), None)
        .unwrap();
    assert_eq!(trap_step.status, 3);
    // Protocol error without trap returns status=3 which triggers transactional rollback -> last_eval preserved.
    let t_after_rb: serde_json::Value =
        serde_json::from_str(&pool.export_atif_json(eid2, &atif_opts).unwrap()).unwrap();
    assert_eq!(t_after_rb["final_metrics"]["extra"]["eval_score"], 1.0);

    // Subsequent committed step clears stale last_eval.
    let ok2 = pool
        .step_transactional(eid2, r#"{"action":"set_status","args":{"next":"closed"}}"#, None, None)
        .unwrap();
    assert_eq!(ok2.status, 0);
    let t_after_mut: serde_json::Value =
        serde_json::from_str(&pool.export_atif_json(eid2, &atif_opts).unwrap()).unwrap();
    assert!(t_after_mut["final_metrics"]["extra"].get("eval_score").is_none());

    // Zero-heap write_canonical_to_mem produces stable SBFK hashes.
    let h1 = pool.state_hash_hex(eid2).unwrap();
    assert_eq!(h1.len(), 64);
    assert_eq!(h1, pool.state_hash_hex(eid2).unwrap());

    // Check write_memfs invalidates last_eval too (use finrisk pool with memfs enabled).
    let mut fcfg = PoolConfig::new(finrisk_wasm_path());
    fcfg.cache_dir = cache_dir.join("finrisk_cache");
    fcfg.num_workers = 1;
    let fpool = SandboxPool::new(fcfg).expect("finrisk pool");
    let fid = fpool.create_envs(1, 9, "{}").unwrap()[0];
    let _ = fpool.evaluate(fid).unwrap();
    let ft1: serde_json::Value =
        serde_json::from_str(&fpool.export_atif_json(fid, &atif_opts).unwrap()).unwrap();
    assert!(ft1["final_metrics"]["extra"].get("eval_score").is_some());
    assert!(fpool.write_memfs(fid, "/note.txt", b"hello").unwrap());
    let ft2: serde_json::Value =
        serde_json::from_str(&fpool.export_atif_json(fid, &atif_opts).unwrap()).unwrap();
    assert!(ft2["final_metrics"]["extra"].get("eval_score").is_none());

    // Parallel export_atif_batch + streaming export_atif_jsonl.
    let many_ids = fpool.create_envs(20, 100, "{}").unwrap();
    let batch = fpool.export_atif_batch(&many_ids, &atif_opts).unwrap();
    assert_eq!(batch.len(), 20);
    let jsonl_path = cache_dir.join("streamed.atif.jsonl");
    assert_eq!(
        fpool.export_atif_jsonl(&many_ids, &jsonl_path, &atif_opts).unwrap(),
        20
    );
    assert_eq!(
        std::fs::read_to_string(&jsonl_path).unwrap().lines().count(),
        20
    );

    let _ = std::fs::remove_dir_all(&cache_dir);
}

#[test]
fn test_round16_atif_unwrapped_args_yaml_flush_seq_http_stub_json_clock_memfs_and_atomic_io() {
    use songbox_core::{
        build_env_wasm_from_str, parse_tool_call_name_and_args, parse_yaml_or_json,
        AtifExportOptions, BuildEnvOptions, SkillPackage,
    };

    // 1. ATIF parse_tool_call_name_and_args unwraps single nested `args` / `arguments` while preserving flat payloads.
    let (n1, a1) = parse_tool_call_name_and_args(r#"{"action":"lookup","args":{"id":"1"}}"#);
    assert_eq!(n1, "lookup");
    assert_eq!(a1, serde_json::json!({"id": "1"}));
    let (n2, a2) = parse_tool_call_name_and_args(r#"{"action":"noop","args":null}"#);
    assert_eq!(n2, "noop");
    assert_eq!(a2, serde_json::json!({}));
    let (n3, a3) = parse_tool_call_name_and_args(r#"{"action":"flat","id":"1","count":2}"#);
    assert_eq!(n3, "flat");
    assert_eq!(a3, serde_json::json!({"id": "1", "count": 2}));
    let (n4, a4) = parse_tool_call_name_and_args(r#"{"action":"call","arguments":{"k":"v"}}"#);
    assert_eq!(n4, "call");
    assert_eq!(a4, serde_json::json!({"k": "v"}));

    // 2. SKILL.md frontmatter strips inline `#` comments & handles single-quoted backslashes cleanly.
    let commented_md = "---\nname: \"demo\" # env name\nversion: '1.2.3' # semver\ndescription: 'win\\path' # raw backslash\ncapabilities: [clock, outbox] # inline flow\n---\n## Tools\n- `ping`: `{\"type\":\"object\",\"properties\":{\"note\":{\"type\":\"string\"}},\"required\":[]}` — Ping\n";
    let pkg = SkillPackage::parse_skill_md(commented_md).expect("parse commented SKILL.md");
    assert_eq!(pkg.name, "demo");
    assert_eq!(pkg.version, "1.2.3");
    assert_eq!(pkg.description, "win\\path");
    assert_eq!(pkg.capabilities, vec!["clock", "outbox"]);

    let commented_list_md = "---\nname: demo2\ncapabilities:\n  - clock # virtual clock\n  - memfs # in-memory fs\n---\n## Tools\n- `ping`: `{}` — Ping\n";
    let pkg2 = SkillPackage::parse_skill_md(commented_list_md).expect("parse list comment SKILL.md");
    assert_eq!(pkg2.capabilities, vec!["clock", "memfs"]);

    // 3. YAML parser supports flush block sequences inside compact sequence items + `|+` keep chomping.
    let flush_yaml = "description: |+\n  line1\n  line2\n\nnext: ok\ntools:\n- name: t1\n  params:\n  - name: p1\n    type: str\n  - name: p2\n    type: int\n";
    let fy = parse_yaml_or_json(flush_yaml).expect("parse flush yaml");
    assert_eq!(fy["description"], "line1\nline2\n\n");
    assert_eq!(fy["next"], "ok");
    assert_eq!(fy["tools"][0]["params"].as_array().unwrap().len(), 2);
    assert_eq!(fy["tools"][0]["params"][1]["name"], "p2");

    // 4. Declarative EnvSpec covering:
    //    - literal "https://self.portal.local" & $clock_ms in init_response (no `self.` corruption!)
    //    - http_stub response_key embedding structured JSON object & falling back cleanly on raw text
    //    - memfs_write + $memfs.<path> read operand in tool response & scenario goals
    //    - $clock_ms comparison in scenario goals
    let r16_spec = r#"
name: r16-env
capabilities: [clock, memfs, http_stub, outbox]
state:
  - { name: booted_at, type: int, default: 0 }
  - { name: last_note, type: str, default: "" }
scenarios:
  - name: default
    init_response:
      portal: "https://self.portal.local"
      boot_clock_ms: $clock_ms
    goals:
      - name: audit_written
        left: $memfs./audit/status.txt
        op: eq
        right: "approved"
      - name: clock_positive
        left: $clock_ms
        op: gt
        right: 0
tools:
  - name: record_quote
    params:
      - { name: pair, type: str, required: true }
      - { name: status, type: str, required: true }
    host_effects:
      - kind: http_stub
        endpoint: /fx/quote
        query:
          pair: $arg.pair
        response_key: fx
      - kind: memfs_write
        path: /audit/status.txt
        content: $arg.status
    mutations:
      - { target: $state.booted_at, op: set, value: $clock_ms }
      - { target: $state.last_note, op: set, value: $arg.status }
    response:
      pair: $arg.pair
  - name: read_audit
    response:
      audit: $memfs./audit/status.txt
      clock_ms: $clock_ms
"#;

    let cache_dir = temp_cache_dir("round16");
    let out_wasm = cache_dir.join("r16.wasm");
    let skill_dir = cache_dir.join("r16_skill");
    let mut opts = BuildEnvOptions::new(&out_wasm);
    opts.cache_dir = Some(cache_dir.join("bcache"));
    opts.skill_dir = Some(skill_dir.clone());
    let art = build_env_wasm_from_str(r16_spec, &opts).expect("build r16 env");
    assert!(!art.cache_hit);

    // Symlink refusal on output_wasm_path.
    #[cfg(unix)]
    {
        let target_file = cache_dir.join("real_target.wasm");
        std::fs::write(&target_file, b"sentinel").unwrap();
        let sym_out = cache_dir.join("symlink_out.wasm");
        std::os::unix::fs::symlink(&target_file, &sym_out).unwrap();
        let mut sym_opts = BuildEnvOptions::new(&sym_out);
        sym_opts.cache_dir = Some(cache_dir.join("bcache"));
        let sym_err = build_env_wasm_from_str(r16_spec, &sym_opts)
            .err()
            .expect("must refuse symlinked output_wasm_path");
        assert!(sym_err.to_string().contains("symlink"), "unexpected: {sym_err}");
        assert_eq!(std::fs::read(&target_file).unwrap(), b"sentinel");
    }

    let mut cfg = PoolConfig::new(&out_wasm)
        .with_skill_dir(&skill_dir)
        .expect("with_skill_dir");
    cfg.cache_dir = cache_dir.join("pcache");
    cfg.num_workers = 4;
    let pool = SandboxPool::new(cfg).expect("pool init");
    assert!(pool.artifact_info().can_fast_reset);

    // Register one structured JSON stub (with >2^53 int) and one plain non-JSON stub.
    pool.register_http_stub(
        "/fx/quote",
        r#"{"pair":"USD/CNY"}"#,
        r#"{"rate":725,"big":9007199254740993}"#,
    );
    pool.register_http_stub("/fx/quote", r#"{"pair":"RAW"}"#, "raw-fallback");

    let eids = pool.create_envs(40, 1000, "{}").unwrap();
    let eid = eids[0];
    let init_res = pool.reset_batch(&[eid], &[1000], &["{}".to_string()]).unwrap();
    let init_json: serde_json::Value = serde_json::from_str(&init_res[0].response_json).unwrap();
    assert_eq!(init_json["portal"], "https://self.portal.local");
    assert!(init_json["boot_clock_ms"].as_i64().unwrap() > 0);

    let s_json = pool
        .step_transactional(
            eid,
            r#"{"action":"record_quote","args":{"pair":"USD/CNY","status":"approved"}}"#,
            None,
            None,
        )
        .unwrap();
    assert_eq!(s_json.status, 0, "resp={}", s_json.response_json);
    let r_json: serde_json::Value = serde_json::from_str(&s_json.response_json).unwrap();
    assert_eq!(r_json["fx"]["rate"], 725);
    assert_eq!(r_json["fx"]["big"], 9007199254740993i64);

    let s_raw = pool
        .step_transactional(
            eid,
            r#"{"action":"record_quote","args":{"pair":"RAW","status":"approved"}}"#,
            None,
            None,
        )
        .unwrap();
    assert_eq!(s_raw.status, 0, "resp={}", s_raw.response_json);
    let r_raw: serde_json::Value = serde_json::from_str(&s_raw.response_json).unwrap();
    assert_eq!(r_raw["fx"], "raw-fallback");

    let s_read = pool
        .step_transactional(eid, r#"{"action":"read_audit","args":{}}"#, None, None)
        .unwrap();
    assert_eq!(s_read.status, 0);
    let r_read: serde_json::Value = serde_json::from_str(&s_read.response_json).unwrap();
    assert_eq!(r_read["audit"], "approved");
    assert!(r_read["clock_ms"].as_i64().unwrap() > 0);

    let ev = pool.evaluate(eid).unwrap();
    assert!(ev.hard_gate_passed, "report: {}", ev.report_json);
    assert_eq!(ev.score, 1.0);

    // ATIF tool_calls[0].arguments is unwrapped!
    let atif_opts = AtifExportOptions::default();
    let atif_val: serde_json::Value =
        serde_json::from_str(&pool.export_atif_json(eid, &atif_opts).unwrap()).unwrap();
    assert_strict_atif_v1_6(&atif_val);
    assert_eq!(
        atif_val["steps"][1]["tool_calls"][0]["arguments"],
        serde_json::json!({"pair": "USD/CNY", "status": "approved"})
    );

    // Parallel chunked export_atif_jsonl across 40 envs preserves deterministic session order.
    let jsonl_path = cache_dir.join("r16_parallel.atif.jsonl");
    assert_eq!(
        pool.export_atif_jsonl(&eids, &jsonl_path, &atif_opts).unwrap(),
        40
    );
    let lines: Vec<String> = std::fs::read_to_string(&jsonl_path)
        .unwrap()
        .lines()
        .map(ToOwned::to_owned)
        .collect();
    assert_eq!(lines.len(), 40);
    for (idx, line) in lines.iter().enumerate() {
        let doc: serde_json::Value = serde_json::from_str(line).unwrap();
        assert_strict_atif_v1_6(&doc);
        assert_eq!(doc["session_id"], format!("songbox-env-{}", eids[idx]));
    }

    let _ = std::fs::remove_dir_all(&cache_dir);
}

#[test]
fn test_round17_parked_epoch_large_cow_stored_bytes_import_step_idx_dotted_keys_rng_and_rel_toolchain() {
    use songbox_core::{
        build_env_wasm_from_str, parse_yaml_or_json, AtifExportOptions, BuildEnvOptions, EnvSpec,
    };

    let cache_dir = temp_cache_dir("round17");

    // 1. Demand-parked EpochTicker still triggers EpochTimeout with high fuel and tight deadline.
    let mut cfg = PoolConfig::new(finrisk_wasm_path());
    cfg.cache_dir = cache_dir.join("epoch_pool");
    cfg.num_workers = 2;
    cfg.base_clock_ms = 1_700_000_000_000;
    cfg.clock_step_delta_ms = 1_000;
    let pool = SandboxPool::new(cfg).expect("pool init");
    let e_epoch = pool.create_envs(1, 7, "{}").unwrap()[0];
    let epoch_res = pool
        .step_transactional(
            e_epoch,
            r#"{"action":"__test_infinite_loop","args":{}}"#,
            Some(5_000_000_000),
            Some(15),
        )
        .unwrap();
    assert_eq!(epoch_res.trap_kind.as_deref(), Some("EpochTimeout"));
    assert!(epoch_res.rolled_back);

    // 2. LargeCowPages snapshot exports/imports as SBSN v1 with identical canonical hash.
    let e_large = pool.create_envs(1, 8, "{}").unwrap()[0];
    let inf = pool
        .step_transactional(
            e_large,
            r#"{"action":"__test_inflate_state","args":{"kilobytes":320}}"#,
            None,
            None,
        )
        .unwrap();
    assert_eq!(inf.status, 0);
    let lk = pool
        .step_transactional(
            e_large,
            r#"{"action":"lookup_customer","args":{"user_id":"USR-1001"}}"#,
            None,
            None,
        )
        .unwrap();
    assert_eq!(lk.status, 0);
    let snap_large = pool.snapshot(e_large).unwrap();
    let (_logical, _stored, _reused, is_cow) = pool.snapshot_stats(snap_large).unwrap();
    assert!(is_cow, "expected LargeCowPages tier");
    let large_blob = pool.export_snapshot(snap_large).unwrap();
    assert!(
        large_blob.len() > 40 * 1024,
        "expected non-empty SBSN v1 blob (> 40 KiB), got {}",
        large_blob.len()
    );
    let large_imp = pool.import_snapshot(&large_blob).unwrap();
    let large_fork = pool.fork(large_imp, None).unwrap();
    assert_eq!(
        pool.state_hash_hex(large_fork).unwrap(),
        pool.state_hash_hex(e_large).unwrap()
    );

    // 3. Distributed import_snapshot preserves step_idx parity & export_atif_jsonl rejects bad ID before file creation.
    let e_steps = pool.create_envs(1, 9, "{}").unwrap()[0];
    pool.step_transactional(
        e_steps,
        r#"{"action":"lookup_customer","args":{"user_id":"USR-1001"}}"#,
        None,
        None,
    )
    .unwrap();
    pool.step_transactional(
        e_steps,
        r#"{"action":"verify_kyc","args":{"user_id":"USR-1001","kyc_pin":"4829"}}"#,
        None,
        None,
    )
    .unwrap();
    let snap2 = pool.snapshot(e_steps).unwrap();
    let blob = pool.export_snapshot(snap2).unwrap();

    let mut cfg2 = PoolConfig::new(finrisk_wasm_path());
    cfg2.cache_dir = cache_dir.join("epoch_pool");
    cfg2.num_workers = 1;
    cfg2.base_clock_ms = 1_700_000_000_000;
    cfg2.clock_step_delta_ms = 1_000;
    let pool2 = SandboxPool::new(cfg2).expect("pool2 init");
    let imported = pool2.import_snapshot(&blob).unwrap();
    let f2 = pool2.fork(imported, None).unwrap();
    pool2.drain_trajectories();
    pool2
        .step_transactional(
            f2,
            r#"{"action":"run_aml_risk_scan","args":{"account_id":"ACC-1001"}}"#,
            None,
            None,
        )
        .unwrap();
    let trajs = pool2.drain_trajectories();
    assert_eq!(trajs.len(), 1);
    assert_eq!(trajs[0].step_idx, 3);

    let missing_jsonl = cache_dir.join("must_not_exist.atif.jsonl");
    assert!(pool2
        .export_atif_jsonl(&[f2, 999_999], &missing_jsonl, &AtifExportOptions::default())
        .is_err());
    assert!(
        !missing_jsonl.exists(),
        "export_atif_jsonl must not create/truncate output file when any env_id is missing"
    );

    // 4. UTF-8 BOM + single-line flow YAML root parsing.
    let flow_bom = "\u{FEFF}{name: bom-flow, scenarios: [{name: s1}], tools: [{name: noop}]}";
    let fv = parse_yaml_or_json(flow_bom).expect("parse BOM flow YAML");
    assert_eq!(fv["name"], "bom-flow");
    assert_eq!(fv["tools"][0]["name"], "noop");

    // 5. Compile-time rejection of missing protected_keys & $random_range in goals.
    let bad_prot = r#"
name: bad-prot
tables:
  - name: users
    key_field: id
    columns:
      - { name: id, type: str, default: "" }
    rows:
      - { id: "alice@example.com" }
scenarios:
  - name: s1
    protected_keys:
      users: ["missing@example.com"]
tools:
  - name: noop
"#;
    assert!(EnvSpec::from_yaml_or_json(bad_prot)
        .err()
        .expect("missing protected key must fail")
        .to_string()
        .contains("missing key"));

    let bad_rng_goal = r#"
name: bad-rng-goal
capabilities: [rng]
scenarios:
  - name: s1
    goals:
      - { left: $random_range.10, op: eq, right: 1 }
tools:
  - name: noop
"#;
    assert!(EnvSpec::from_yaml_or_json(bad_rng_goal)
        .err()
        .expect("$random_range in goal must fail")
        .to_string()
        .contains("not allowed in pure verifier assertions"));

    // 6. Dotted table keys + deterministic $random_range.<N> + relative moon_bin/moon_home discovery.
    let r17_spec = r#"
name: r17-env
capabilities: [clock, rng]
state:
  - { name: otp, type: int, default: -1 }
tables:
  - name: users
    key_field: email
    columns:
      - { name: email, type: str, default: "" }
      - { name: verified, type: bool, default: false }
    rows:
      - { email: "alice@example.com", verified: false }
      - { email: "bob@example.com", verified: false }
scenarios:
  - name: default
    protected_keys:
      users: ["bob@example.com"]
    goals:
      - name: alice_verified
        left: $table.users.alice@example.com.verified
        op: eq
        right: true
tools:
  - name: issue_otp
    mutations:
      - { target: $state.otp, op: set, value: $random_range.1000000 }
    response:
      otp: $state.otp
  - name: verify_alice
    mutations:
      - { target: $table.users.alice@example.com.verified, op: set, value: true }
    response:
      verified: $table.users.alice@example.com.verified
"#;

    let out_wasm = cache_dir.join("r17.wasm");
    let skill_dir = cache_dir.join("r17_skill");
    let mut opts = BuildEnvOptions::new(&out_wasm);
    opts.cache_dir = Some(cache_dir.join("bcache"));
    opts.skill_dir = Some(skill_dir.clone());
    // Pass relative moon_bin/moon_home when local .toolchains exists to verify cwd resolution.
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    if root.join(".toolchains/moon/bin/moon").exists() {
        opts.moon_bin = Some("moon".to_string());
        opts.moon_home = Some(PathBuf::from("../../.toolchains/moon"));
    }
    let art = build_env_wasm_from_str(r17_spec, &opts).expect("build r17 env");
    assert!(!art.cache_hit);

    let mut rcfg = PoolConfig::new(&out_wasm)
        .with_skill_dir(&skill_dir)
        .expect("with_skill_dir");
    rcfg.cache_dir = cache_dir.join("rcache");
    rcfg.num_workers = 2;
    let rpool = SandboxPool::new(rcfg).expect("rpool init");
    let a = rpool.create_envs(1, 2026, "{}").unwrap()[0];
    let b = rpool.create_envs(1, 2026, "{}").unwrap()[0];
    let o1: serde_json::Value = serde_json::from_str(
        &rpool
            .step_transactional(a, r#"{"action":"issue_otp","args":{}}"#, None, None)
            .unwrap()
            .response_json,
    )
    .unwrap();
    let o2: serde_json::Value = serde_json::from_str(
        &rpool
            .step_transactional(b, r#"{"action":"issue_otp","args":{}}"#, None, None)
            .unwrap()
            .response_json,
    )
    .unwrap();
    let otp1 = o1["otp"].as_i64().unwrap();
    assert!((0..1_000_000).contains(&otp1));
    assert_eq!(otp1, o2["otp"].as_i64().unwrap());

    rpool
        .step_transactional(a, r#"{"action":"verify_alice","args":{}}"#, None, None)
        .unwrap();
    let ev = rpool.evaluate(a).unwrap();
    assert!(ev.hard_gate_passed, "report: {}", ev.report_json);
    assert_eq!(ev.score, 1.0);

    // Missing moon compiler returns actionable remediation message.
    let missing_spec = r#"
name: missing-moon-remediation
scenarios:
  - name: s1
tools:
  - name: noop
"#;
    let mut missing_opts = BuildEnvOptions::new(cache_dir.join("missing.wasm"));
    missing_opts.cache_dir = Some(cache_dir.join("missing_bcache"));
    missing_opts.moon_bin = Some("/nonexistent/moon_binary".to_string());
    let missing_err = build_env_wasm_from_str(missing_spec, &missing_opts)
        .err()
        .expect("expected missing moon error")
        .to_string();
    assert!(
        missing_err.contains("MoonBit CLI")
            && missing_err.contains("https://cli.moonbitlang.com/install/unix.sh"),
        "unexpected missing moon error: {missing_err}"
    );

    let _ = std::fs::remove_dir_all(&cache_dir);
}

#[test]
fn test_round18_atomic_builder_mutations_immutable_pk_single_quote_yaml_and_rollback_eval_reset() {
    use songbox_core::{
        build_env_wasm_from_str, parse_yaml_or_json, AtifExportOptions, BuildEnvOptions, EnvSpec,
        SkillPackage,
    };

    let cache_dir = temp_cache_dir("round18");

    // 1. YAML 1.2 `''` escaped single quotes with `#` and `: ` + `--- # comment` header.
    let sq_yaml = "--- # header comment\nname: sq-env\ndescription: 'Alice''s #1 note: ok'\nscenarios:\n  - name: s1\ntools:\n  - name: noop\n";
    let parsed = parse_yaml_or_json(sq_yaml).expect("parse single-quoted YAML");
    assert_eq!(parsed["description"], "Alice's #1 note: ok");

    let skill_md = "---\nname: 'Alice''s #1 skill'\nversion: 0.1.0\ndescription: 'Check: ''ok'' #fine'\ncapabilities: ['clock', 'memfs']\n---\n\n## Tools\n- `lookup_customer`: `{\"user_id\": string}` — Lookup\n";
    let skill = SkillPackage::parse_skill_md(skill_md).expect("parse single-quoted SKILL.md");
    assert_eq!(skill.name, "Alice's #1 skill");
    assert_eq!(skill.description, "Check: 'ok' #fine");
    assert_eq!(skill.capabilities, vec!["clock", "memfs"]);

    // 2. Immutable primary key column rejected at validation time.
    let pk_mut_yaml = r#"
name: pk-mut-bad
tables:
  - name: users
    key_field: user_id
    columns:
      - { name: user_id, type: str, default: "" }
      - { name: role, type: str, default: "guest" }
    rows:
      - { user_id: "u1", role: "guest" }
scenarios:
  - name: s1
tools:
  - name: rename_pk
    params:
      - { name: uid, type: str, required: true }
    bind_rows:
      - { binding: u, table: users, key_arg: uid }
    mutations:
      - { target: $u.user_id, op: set, value: "u2" }
"#;
    let pk_err = EnvSpec::from_yaml_or_json(pk_mut_yaml)
        .err()
        .expect("mutating primary key must fail")
        .to_string();
    assert!(
        pk_err.contains("cannot mutate primary key column"),
        "unexpected error: {pk_err}"
    );

    // 3. All-or-nothing atomic mutations:
    //    - failing TableCell lookup on mutation[1] must NOT persist mutation[0].
    //    - failing deferred enum check on mutation[2] (reading mutation[1]) must roll back both.
    let atomic_yaml = r#"
name: r18-atomic-mut
state:
  - { name: counter, type: int, default: 0 }
  - { name: next_status, type: str, default: "open" }
  - { name: status, type: str, default: "open", enum_values: ["open", "closed"] }
tables:
  - name: users
    key_field: email
    columns:
      - { name: email, type: str, default: "" }
      - { name: verified, type: bool, default: false }
    rows:
      - { email: "alice@example.com", verified: false }
scenarios:
  - name: s1
tools:
  - name: fail_missing_row
    mutations:
      - { target: $state.counter, op: add, value: 1 }
      - { target: $table.users.missing@example.com.verified, op: set, value: true }
    response:
      counter: $state.counter
  - name: fail_deferred_enum
    params:
      - { name: bad, type: str, required: true }
    mutations:
      - { target: $state.counter, op: add, value: 10 }
      - { target: $state.next_status, op: set, value: $arg.bad }
      - { target: $state.status, op: set, value: $state.next_status }
    response:
      counter: $state.counter
  - name: read_state
    response:
      counter: $state.counter
      next_status: $state.next_status
      status: $state.status
"#;
    let out_wasm = cache_dir.join("r18_atomic.wasm");
    let skill_dir = cache_dir.join("r18_skill");
    let mut opts = BuildEnvOptions::new(&out_wasm);
    opts.cache_dir = Some(cache_dir.join("bcache"));
    opts.skill_dir = Some(skill_dir.clone());
    build_env_wasm_from_str(atomic_yaml, &opts).expect("compile atomic env");

    let mut cfg = PoolConfig::new(&out_wasm)
        .with_skill_dir(&skill_dir)
        .expect("with_skill_dir");
    cfg.cache_dir = cache_dir.join("pcache");
    cfg.num_workers = 1;
    let pool = SandboxPool::new(cfg).expect("atomic pool init");
    let e = pool.create_envs(1, 18, r#"{"scenario":"s1"}"#).unwrap()[0];

    let r_miss = pool
        .step_transactional(e, r#"{"action":"fail_missing_row","args":{}}"#, None, None)
        .unwrap();
    assert_eq!(r_miss.status, 1);
    let r_enum = pool
        .step_transactional(
            e,
            r#"{"action":"fail_deferred_enum","args":{"bad":"invalid_state"}}"#,
            None,
            None,
        )
        .unwrap();
    assert_eq!(r_enum.status, 1);
    let st: serde_json::Value = serde_json::from_str(
        &pool
            .step_transactional(e, r#"{"action":"read_state","args":{}}"#, None, None)
            .unwrap()
            .response_json,
    )
    .unwrap();
    assert_eq!(st["counter"], 0, "counter must remain 0 after failed atomic mutations");
    assert_eq!(st["next_status"], "open");
    assert_eq!(st["status"], "open");

    // 4. rollback() clears stale last_eval even when max_trajectory_records == 0.
    let mut rb_cfg = PoolConfig::new(finrisk_wasm_path());
    rb_cfg.cache_dir = cache_dir.join("rb_cache");
    rb_cfg.num_workers = 1;
    rb_cfg.max_trajectory_records = 0;
    let rb_pool = SandboxPool::new(rb_cfg).expect("rb pool init");
    let re = rb_pool.create_envs(1, 18, "{}").unwrap()[0];
    let snap = rb_pool.snapshot(re).unwrap();
    let _ = rb_pool.evaluate(re).unwrap();
    rb_pool.rollback(re, snap).unwrap();
    let atif_raw = rb_pool
        .export_atif_json(re, &AtifExportOptions::default())
        .unwrap();
    let atif: serde_json::Value = serde_json::from_str(&atif_raw).unwrap();
    assert_eq!(atif["extra"]["parent_snapshot_id"], snap);
    assert!(atif["final_metrics"]["extra"].get("eval_score").is_none());
    assert!(atif["final_metrics"]["extra"].get("hard_gate_passed").is_none());
    assert!(atif["final_metrics"]["extra"].get("eval_report").is_none());

    let _ = std::fs::remove_dir_all(&cache_dir);
}

#[test]
fn test_round19_http_stub_memo_eviction_after_512_nonces() {
    use songbox_core::host_bus::SemanticStubRegistry;
    use std::sync::Arc;

    let mut reg = SemanticStubRegistry::new();
    reg.register(
        "/v1/aml",
        r#"{"account_id":"ACC-1001"}"#,
        r#"{"risk_score":12}"#,
    );
    let resp: Arc<str> = Arc::from(r#"{"risk_score":12}"#);

    // Fill raw_memo beyond MAX_RAW_STUB_MEMO_ENTRIES (512) using distinct ephemeral nonces.
    for i in 0..600usize {
        let req = format!(r#"{{"account_id":"ACC-1001","nonce":"n-{i}"}}"#);
        reg.cache_raw(&req, "/v1/aml", Some(Arc::clone(&resp)));
    }

    // Previously, cache_raw froze permanently at entry 512 so entry 599 never cached.
    let late_req = r#"{"account_id":"ACC-1001","nonce":"n-599"}"#;
    let hit = reg
        .lookup_raw(late_req)
        .expect("entry inserted after 512 nonces must hit raw_memo");
    assert_eq!(hit.0.as_ref(), "/v1/aml");
    assert_eq!(hit.1.as_deref(), Some(r#"{"risk_score":12}"#));

    // Old evicted entry from epoch 0 should be absent after generational clear.
    let early_req = r#"{"account_id":"ACC-1001","nonce":"n-0"}"#;
    assert!(
        reg.lookup_raw(early_req).is_none(),
        "expected evicted epoch-0 entry n-0 to be cleared after 512 cap"
    );

    // Verify canonical semantic stub registry remains completely intact.
    let parsed: serde_json::Value = serde_json::from_str(early_req).unwrap();
    assert_eq!(reg.lookup("/v1/aml", &parsed), Some(r#"{"risk_score":12}"#));
}

#[test]
fn test_round20_reset_clears_parent_snap_zero_traj_dedup_ok_key_and_skill_cache_reload() {
    use songbox_core::{build_env_wasm_from_str, AtifExportOptions, BuildEnvOptions};

    let cache_dir = std::env::temp_dir().join(format!(
        "songbox_r20_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&cache_dir);
    std::fs::create_dir_all(&cache_dir).unwrap();

    // 1. reset_batch unconditionally clears stale parent_snapshot_id when max_trajectory_records == 0.
    let mut cfg = PoolConfig::new(finrisk_wasm_path());
    cfg.cache_dir = cache_dir.join("pcache");
    cfg.num_workers = 1;
    cfg.max_trajectory_records = 0;
    let pool = SandboxPool::new(cfg).expect("pool init");
    let e0 = pool.create_envs(1, 20, "{}").unwrap()[0];
    let snap = pool.snapshot(e0).unwrap();
    let forked = pool.fork(snap, None).unwrap();
    let pre_atif: serde_json::Value = serde_json::from_str(
        &pool
            .export_atif_json(forked, &AtifExportOptions::default())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(pre_atif["extra"]["parent_snapshot_id"], snap);
    let _ = pool.reset_batch(&[forked], &[21], &["{}".to_string()]).unwrap();
    let post_atif: serde_json::Value = serde_json::from_str(
        &pool
            .export_atif_json(forked, &AtifExportOptions::default())
            .unwrap(),
    )
    .unwrap();
    assert!(
        post_atif.get("extra").is_none() || post_atif["extra"].get("parent_snapshot_id").is_none(),
        "stale parent_snapshot_id must be cleared after reset_batch even with max_trajectory_records=0: {post_atif}"
    );

    // 2. SandboxPool::load_skill_package reloads SKILL.md when mtime/len changes on disk.
    let skill_dir = cache_dir.join("skill_reload");
    std::fs::create_dir_all(&skill_dir).unwrap();
    let skill_md = skill_dir.join("SKILL.md");
    std::fs::write(
        &skill_md,
        "---\nname: reload-test\nversion: 0.1.0\ncapabilities: [clock]\n---\n\n## Tools\n\n- `tool_a`: `{\"type\":\"object\",\"properties\":{}}` — Tool A\n",
    )
    .unwrap();
    let pkg1 = pool.load_skill_package(&skill_dir).unwrap();
    assert_eq!(pkg1.tools.len(), 1);
    assert_eq!(pkg1.tools[0].name, "tool_a");
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(
        &skill_md,
        "---\nname: reload-test\nversion: 0.2.0\ncapabilities: [clock]\n---\n\n## Tools\n\n- `tool_a`: `{\"type\":\"object\",\"properties\":{}}` — Tool A\n- `tool_b`: `{\"type\":\"object\",\"properties\":{}}` — Tool B updated\n",
    )
    .unwrap();
    let pkg2 = pool.load_skill_package(&skill_dir).unwrap();
    assert_eq!(pkg2.tools.len(), 2, "expected SKILL.md reload on updated file");
    assert_eq!(pkg2.tools[1].name, "tool_b");

    // 3. EnvBuilder deduplicates custom `"ok"` response key & rejects reserved `"tool"`/`"prune_branch"`/`"scenario"`.
    let custom_ok_yaml = r#"name: dedup-ok
version: 0.1.0
scenarios:
  - name: s1
    init_response:
      ok: false
tools:
  - name: check_ok
    response:
      ok: false
"#;
    let out_wasm = cache_dir.join("dedup_ok.wasm");
    let mut bopts = BuildEnvOptions::new(&out_wasm);
    bopts.cache_dir = Some(cache_dir.join("bcache"));
    bopts.skill_dir = Some(cache_dir.join("dskill"));
    build_env_wasm_from_str(custom_ok_yaml, &bopts).expect("build dedup_ok");
    let mut dcfg = PoolConfig::new(&out_wasm);
    dcfg.cache_dir = cache_dir.join("dpcache");
    dcfg.num_workers = 1;
    let dpool = SandboxPool::new(dcfg).expect("dpool init");
    let de = dpool.create_envs(1, 1, r#"{"scenario":"s1"}"#).unwrap()[0];
    let init_res = dpool
        .reset_batch(&[de], &[2], &[r#"{"scenario":"s1"}"#.to_string()])
        .unwrap();
    assert_eq!(
        init_res[0].response_json.matches("\"ok\":").count(),
        1,
        "init_response must not duplicate 'ok' key: {}",
        init_res[0].response_json
    );
    let step_res = dpool
        .step_transactional(de, r#"{"action":"check_ok","args":{}}"#, None, None)
        .unwrap();
    assert_eq!(
        step_res.response_json.matches("\"ok\":").count(),
        1,
        "tool response must not duplicate 'ok' key: {}",
        step_res.response_json
    );
    let v: serde_json::Value = serde_json::from_str(&step_res.response_json).unwrap();
    assert_eq!(v["ok"], false);

    let reserved_err = build_env_wasm_from_str(
        r#"name: bad-reserved
scenarios: [{name: s1}]
tools: [{name: t1, response: {prune_branch: true}}]"#,
        &bopts,
    )
    .unwrap_err();
    assert!(
        reserved_err.to_string().contains("reserved key `prune_branch`"),
        "unexpected err: {reserved_err}"
    );
    let reserved_init_err = build_env_wasm_from_str(
        r#"name: bad-init-reserved
scenarios: [{name: s1, init_response: {scenario: "other"}}]
tools: [{name: t1}]"#,
        &bopts,
    )
    .unwrap_err();
    assert!(
        reserved_init_err.to_string().contains("reserved key `scenario`"),
        "unexpected err: {reserved_init_err}"
    );
    let dup_http_key_err = build_env_wasm_from_str(
        r#"name: bad-dup-http-key
scenarios: [{name: s1}]
tools:
  - name: t1
    host_effects:
      - {kind: http_stub, endpoint: /a, query: {}, response_key: quote}
    response:
      quote: "hello""#,
        &bopts,
    )
    .unwrap_err();
    assert!(
        dup_http_key_err.to_string().contains("duplicate response key `quote`"),
        "unexpected err: {dup_http_key_err}"
    );

    let _ = std::fs::remove_dir_all(&cache_dir);
}

#[test]
fn test_round21_reseed_branch_zero_seed_multiline_flow_yaml_and_codemode_epoch_timeout() {
    use songbox_core::host_bus::{CapabilityPolicy, HostCtx, SemanticStubRegistry};
    use songbox_core::{parse_yaml_or_json, CodeModeEngine, EnvSpec};
    use std::sync::Arc;

    // 1. HostCtx::reseed_branch(0) avoids zero-seed fixed point & mixes word_pos/clock.
    let stubs = Arc::new(SemanticStubRegistry::new());
    let policy = Arc::new(CapabilityPolicy::default());
    let mut c0 = HostCtx::new(0, 1_000, 100, Arc::clone(&stubs), Arc::clone(&policy));
    let parent_first = c0.clone().next_random_u64();
    c0.reseed_branch(0);
    assert_ne!(
        c0.rng_seed, 0,
        "reseed_branch(0) from seed 0 must not collapse to fixed point 0"
    );
    assert_ne!(
        c0.next_random_u64(),
        parent_first,
        "reseed_branch(0) must not replay parent's turn-1 RNG output"
    );

    let mut d1 = HostCtx::new(42, 1_000, 100, Arc::clone(&stubs), Arc::clone(&policy));
    let mut d2 = HostCtx::new(42, 1_000, 100, Arc::clone(&stubs), Arc::clone(&policy));
    let _ = d2.next_random_u64();
    d2.advance_clock();
    d1.reseed_branch(7);
    d2.reseed_branch(7);
    assert_ne!(
        d1.rng_seed, d2.rng_seed,
        "branches forked at different depths/clocks with same offset must get distinct seeds"
    );

    // Determinism check for identical parent state + branch offset.
    let mut e1 = HostCtx::new(42, 2_000, 100, Arc::clone(&stubs), Arc::clone(&policy));
    let mut e2 = HostCtx::new(42, 2_000, 100, Arc::clone(&stubs), Arc::clone(&policy));
    e1.reseed_branch(7);
    e2.reseed_branch(7);
    assert_eq!(e1.next_random_u64(), e2.next_random_u64());

    // 2. Multi-line flow sequences and mappings with inline comments & trailing commas.
    let ml_yaml = r#"
name: multiline-flow-env
capabilities: [
  clock, # inline comment
  rng,
]
scenarios: [
  {
    name: s1,
    description: "line with [brackets] and # hash",
  },
]
tools:
  - name: noop
    params: [
      {
        name: note,
        type: str,
        default: 'it''s [ok]',
      },
    ]
    response: {
      echo: $arg.note, # keep comment stripped
    }
"#;
    let parsed = parse_yaml_or_json(ml_yaml).expect("parse multi-line flow YAML");
    assert_eq!(parsed["capabilities"], serde_json::json!(["clock", "rng"]));
    assert_eq!(
        parsed["tools"][0]["params"][0]["default"],
        serde_json::json!("it's [ok]")
    );
    let _spec = EnvSpec::from_yaml_or_json(ml_yaml).expect("validate multi-line flow EnvSpec");

    let unterm_err = parse_yaml_or_json("capabilities: [\n  clock,\n").unwrap_err();
    assert!(
        unterm_err.to_string().contains("unterminated flow collection"),
        "unexpected unterminated flow error: {unterm_err}"
    );

    // 3. CodeModeEngine::run_script_jit_with_options enforces per-call epoch_deadline_ms.
    let cache_dir = temp_cache_dir("round21_cm");
    let ws = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("moonbit")
        .join("codemode-workspace");
    let cm = CodeModeEngine::new(&ws, &cache_dir, "moon", None).expect("codemode init");
    let zero_err = cm
        .run_script_jit_with_options("pub fn skill_run(x : Int) -> Int { x }", 1, 1000, Some(0))
        .unwrap_err();
    assert!(zero_err.to_string().contains("epoch_deadline_ms"));

    let loop_src = r#"
///|
#export_name("skill_run")
pub fn skill_run(x : Int32) -> Int32 {
  let mut v = x
  while (v & 1) == (v & 1) {
    v = v + 1
  }
  v
}
"#;
    let res = cm
        .run_script_jit_with_options(loop_src, 0, 5_000_000_000, Some(20))
        .expect("run infinite loop jit");
    assert!(!res.ok, "infinite loop must trap");
    assert_eq!(res.trap_kind.as_deref(), Some("EpochTimeout"));
    let _ = std::fs::remove_dir_all(&cache_dir);
}

#[test]
fn test_round22_checked_i64_overflow_atomic_rollback_and_yaml_block_scalar_tabs() {
    use songbox_core::{build_env_wasm_from_str, parse_yaml_or_json, BuildEnvOptions, EnvSpec};

    // 1. YAML block scalars preserve literal tabs, blank/comment tabs are allowed,
    //    and structural / block-indent tabs are still rejected.
    let tab_yaml = concat!(
        "name: r22-overflow-tabs\n",
        "\t# tab-indented comment is valid\n",
        "\t\t\n",
        "description: |-\n",
        "  col1\tcol2\n",
        "  \tleading_tab_content\n",
        "  \n",
        "\t\n",
        "  row2\tval2\n",
        "capabilities: [clock, outbox]\n",
        "state:\n",
        "  - { name: balance, type: i64, default: 1000 }\n",
        "  - { name: tx_count, type: i64, default: 0 }\n",
        "scenarios:\n",
        "  - name: ledger_check\n",
        "    goals:\n",
        "      - { name: ok_bal, left: $state.balance, op: eq, right: 1500 }\n",
        "tools:\n",
        "  - name: credit_account\n",
        "    params:\n",
        "      - { name: amount, type: i64 }\n",
        "    mutations:\n",
        "      - { target: $state.tx_count, op: add, value: 1 }\n",
        "      - { target: $state.balance, op: add, value: $arg.amount }\n",
        "    set_milestones: [mutated]\n",
        "    host_effects:\n",
        "      - kind: emit_outbox\n",
        "        topic: ledger.credit\n",
        "        fields:\n",
        "          amount: $arg.amount\n",
        "    response: { ok: true, balance: $state.balance, tx_count: $state.tx_count }\n",
        "  - name: debit_account\n",
        "    params:\n",
        "      - { name: amount, type: i64 }\n",
        "    mutations:\n",
        "      - { target: $state.tx_count, op: add, value: 1 }\n",
        "      - { target: $state.balance, op: sub, value: $arg.amount }\n",
        "    set_milestones: [debited]\n",
        "    host_effects:\n",
        "      - kind: emit_outbox\n",
        "        topic: ledger.debit\n",
        "        fields:\n",
        "          amount: $arg.amount\n",
        "    response: { ok: true, balance: $state.balance, tx_count: $state.tx_count }\n",
    );

    let parsed = parse_yaml_or_json(tab_yaml).expect("parse YAML with block scalar literal tabs");
    assert_eq!(
        parsed["description"],
        "col1\tcol2\n\tleading_tab_content\n\n\nrow2\tval2"
    );
    let _spec = EnvSpec::from_yaml_or_json(tab_yaml).expect("validate r22 EnvSpec");

    let bad_struct_tab = "\tname: bad\n";
    let err1 = parse_yaml_or_json(bad_struct_tab).unwrap_err();
    assert!(
        err1.to_string()
            .contains("tab indentation is not supported; use spaces"),
        "unexpected structural tab error: {err1}"
    );
    let bad_block_tab = "description: |-\n  ok\n\tbad\n";
    let err2 = parse_yaml_or_json(bad_block_tab).unwrap_err();
    assert!(
        err2.to_string()
            .contains("tab indentation is not supported; use spaces"),
        "unexpected block tab error: {err2}"
    );

    // 2. Compile generated MoonBit env and verify checked Int64 add/sub atomic rollback.
    let cache_dir = temp_cache_dir("round22_overflow");
    let out_wasm = cache_dir.join("r22_overflow.wasm");
    let mut opts = BuildEnvOptions::new(&out_wasm);
    opts.cache_dir = Some(cache_dir.join("builder_cache"));
    opts.optimize = true;
    build_env_wasm_from_str(tab_yaml, &opts).expect("compile r22 overflow env");

    let mut cfg = PoolConfig::new(&out_wasm);
    cfg.cache_dir = cache_dir.join("pool_cache");
    cfg.num_workers = 1;
    let pool = SandboxPool::new(cfg).expect("pool init");
    let env_id = pool
        .create_envs(1, 22, r#"{"scenario":"ledger_check"}"#)
        .unwrap()[0];

    let ok_step = pool
        .step_transactional(
            env_id,
            r#"{"action":"credit_account","args":{"amount":500}}"#,
            None,
            None,
        )
        .unwrap();
    assert_eq!(ok_step.status, 0, "resp={}", ok_step.response_json);
    let ok_json: serde_json::Value = serde_json::from_str(&ok_step.response_json).unwrap();
    assert_eq!(ok_json["balance"], 1500);
    assert_eq!(ok_json["tx_count"], 1);
    assert_eq!(pool.drain_outbox(env_id).unwrap().len(), 1);

    let hash_before_ovf = pool.state_hash(env_id).unwrap();
    let ovf = pool
        .step_transactional(
            env_id,
            r#"{"action":"credit_account","args":{"amount":9223372036854775800}}"#,
            None,
            None,
        )
        .unwrap();
    assert_eq!(ovf.status, 1, "expected STATUS_DOMAIN_ERR, got {ovf:?}");
    assert!(
        ovf.response_json.contains("ARITHMETIC_OVERFLOW"),
        "expected ARITHMETIC_OVERFLOW, got {}",
        ovf.response_json
    );
    assert_eq!(
        pool.state_hash(env_id).unwrap(),
        hash_before_ovf,
        "prior tx_count mutation and milestones must roll back atomically on Add overflow"
    );
    assert_eq!(
        pool.drain_outbox(env_id).unwrap().len(),
        0,
        "overflow must not emit outbox event"
    );

    // Move balance negative cleanly, then trigger Int64::MIN underflow on Sub.
    let neg_step = pool
        .step_transactional(
            env_id,
            r#"{"action":"debit_account","args":{"amount":9223372036854775807}}"#,
            None,
            None,
        )
        .unwrap();
    assert_eq!(neg_step.status, 0, "resp={}", neg_step.response_json);
    assert_eq!(pool.drain_outbox(env_id).unwrap().len(), 1);

    let hash_before_udf = pool.state_hash(env_id).unwrap();
    let udf = pool
        .step_transactional(
            env_id,
            r#"{"action":"debit_account","args":{"amount":9223372036854775807}}"#,
            None,
            None,
        )
        .unwrap();
    assert_eq!(udf.status, 1, "expected STATUS_DOMAIN_ERR, got {udf:?}");
    assert!(
        udf.response_json.contains("ARITHMETIC_OVERFLOW"),
        "expected ARITHMETIC_OVERFLOW on Sub underflow, got {}",
        udf.response_json
    );
    assert_eq!(
        pool.state_hash(env_id).unwrap(),
        hash_before_udf,
        "prior tx_count mutation and milestones must roll back atomically on Sub underflow"
    );
    assert_eq!(pool.drain_outbox(env_id).unwrap().len(), 0);

    let _ = std::fs::remove_dir_all(&cache_dir);
}

#[test]
fn test_round23_codemode_check_and_distill_offline_skill_cache_hit() {
    let cache_dir = temp_cache_dir("round23_cm_offline");
    let ws = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("moonbit")
        .join("codemode-workspace");
    let cm1 = CodeModeEngine::new(&ws, &cache_dir, "moon", None).expect("cm1 init");
    let script = r#"
///|
#export_name("skill_run")
pub fn skill_run(x : Int32) -> Int32 {
  x + 41
}
"#;
    let first = cm1
        .run_script_jit(script, 1, 100_000)
        .expect("cm1 cold compile");
    assert!(first.ok);
    assert_eq!(first.return_value, 42);

    // A brand-new engine without a moon binary serves check_and_distill from disk cache.
    let cm2 =
        CodeModeEngine::new(&ws, &cache_dir, "/nonexistent/moon_binary", None).expect("cm2 init");
    let diag = cm2
        .check_and_distill(script)
        .expect("offline check_and_distill cache hit");
    assert!(diag.ok);
    assert_eq!(diag.error_count, 0);
    assert_eq!(diag.check_latency_ms, 0.0);
    assert_eq!(diag.compact_prompt, "OK");

    let _ = std::fs::remove_dir_all(&cache_dir);
}

#[test]
fn test_round24_builder_protocol_err_preserves_dfa_step_idx_crlf_skill_md_and_overflow_write() {
    use songbox_core::{build_env_wasm_from_str, BuildEnvOptions, EnvSpec, SkillPackage};

    let spec_yaml = concat!(
        "name: r24-dfa-crlf\n",
        "description: \"line1\\r\\nline2\"\n",
        "capabilities: [clock]\n",
        "compliance_rules:\n",
        "  - id: R1\n",
        "    description: \"rule line1\\r\\nrule line2\"\n",
        "state:\n",
        "  - { name: done, type: bool, default: false }\n",
        "scenarios:\n",
        "  - name: s1\n",
        "    goals:\n",
        "      - { name: ok_done, left: $state.done, op: eq, right: true }\n",
        "tools:\n",
        "  - name: guarded_op\n",
        "    description: \"tool line1\\r\\ntool line2\"\n",
        "    params:\n",
        "      - { name: amount, type: i64, required: true }\n",
        "    require_milestones:\n",
        "      - { milestone: auth_ok, rule_id: R1, reason: \"must auth\" }\n",
        "    mutations:\n",
        "      - { target: $state.done, op: set, value: true }\n",
        "    response: { ok: true }\n",
        "  - name: overflow_probe\n",
        "    description: \"verify @sdk.write_output_bytes > 32 KiB overflow commit\"\n",
        "    custom_moonbit: |\n",
        "      let bbuf = Buffer(capacity=40000)\n",
        "      let mut k = 0\n",
        "      while k < 40000 { bbuf.write_byte(b'a'); k = k + 1 }\n",
        "      let _st = @sdk.write_output_bytes(@sdk.STATUS_OK, bbuf.to_bytes())\n",
        "      let ptr_ok = @sdk.mem_load32(@sdk.HDR_OUT_PTR) >= @sdk.OUT_BUF_BASE + @sdk.OUT_BUF_CAP\n",
        "      let len_ok = @sdk.mem_load32(@sdk.HDR_OUT_LEN) == 40000\n",
        "      @sdk.abi_reset_header()\n",
        "      if !ptr_ok || !len_ok {\n",
        "        return (@sdk.STATUS_DOMAIN_ERR, b\"{\\\"ok\\\":false,\\\"err\\\":\\\"OVERFLOW_FAILED\\\"}\", false)\n",
        "      }\n",
        "    response: { ok: true }\n",
    );

    let spec = EnvSpec::from_yaml_or_json(spec_yaml).expect("parse r24 EnvSpec");
    let sources = spec.render_sources().expect("render r24 sources");
    assert!(
        !sources.skill_md.contains('\r'),
        "rendered SKILL.md must not contain raw CR bytes: {:?}",
        sources.skill_md
    );
    let _pkg = SkillPackage::parse_skill_md(&sources.skill_md).expect("parse r24 SKILL.md");

    let cache_dir = temp_cache_dir("round24_builder_dfa");
    let out_wasm = cache_dir.join("r24_dfa.wasm");
    let mut opts = BuildEnvOptions::new(&out_wasm);
    opts.cache_dir = Some(cache_dir.join("builder_cache"));
    opts.optimize = true;
    build_env_wasm_from_str(spec_yaml, &opts).expect("compile r24 env");

    let mut cfg = PoolConfig::new(&out_wasm);
    cfg.cache_dir = cache_dir.join("pool_cache");
    cfg.num_workers = 1;
    let pool = SandboxPool::new(cfg).expect("pool init");
    let env_id = pool.create_envs(1, 24, r#"{"scenario":"s1"}"#).unwrap()[0];

    // Non-transactional protocol errors must NOT advance ComplianceDFA.step_idx.
    let unk = pool
        .step(env_id, r#"{"action":"unknown_tool","args":{}}"#, None, None)
        .unwrap();
    assert_eq!(unk.status, 3);
    let miss_arg = pool
        .step(env_id, r#"{"action":"guarded_op","args":{}}"#, None, None)
        .unwrap();
    assert_eq!(miss_arg.status, 3);

    // First valid tool call hits R1 violation at step_idx == 1 (not 3!).
    let r1 = pool
        .step(
            env_id,
            r#"{"action":"guarded_op","args":{"amount":100}}"#,
            None,
            None,
        )
        .unwrap();
    assert_eq!(r1.status, 2);
    let ev = pool.evaluate(env_id).unwrap();
    let rep: serde_json::Value = serde_json::from_str(&ev.report_json).unwrap();
    assert_eq!(rep["violations"][0]["rule_id"], "R1");
    assert_eq!(
        rep["violations"][0]["step_idx"], 1,
        "protocol errors must not advance ComplianceDFA step_idx: {rep}"
    );

    // Verify @sdk.write_output_bytes automatically commits > 32 KiB payloads to overflow memory.
    let ovf_env = pool.create_envs(1, 25, r#"{"scenario":"s1"}"#).unwrap()[0];
    let ovf = pool
        .step_transactional(
            ovf_env,
            r#"{"action":"overflow_probe","args":{}}"#,
            Some(10_000_000),
            None,
        )
        .unwrap();
    assert_eq!(ovf.status, 0, "overflow probe failed: {}", ovf.response_json);

    let _ = std::fs::remove_dir_all(&cache_dir);
}

#[test]
fn test_round25_codemode_fingerprint_ignores_symlink_cycles_and_ephemeral_runner_artifacts() {
    fn copy_ws_dir(src: &std::path::Path, dst: &std::path::Path) {
        std::fs::create_dir_all(dst).unwrap();
        for entry in std::fs::read_dir(src).unwrap().flatten() {
            let ft = entry.file_type().unwrap();
            let from = entry.path();
            let to = dst.join(entry.file_name());
            if ft.is_dir() {
                if entry.file_name() == "target" || entry.file_name() == "_build" {
                    continue;
                }
                copy_ws_dir(&from, &to);
            } else if ft.is_file() {
                std::fs::copy(&from, &to).unwrap();
            }
        }
    }

    let tmp = temp_cache_dir("round25_cm_fp");
    let ws_src = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("moonbit")
        .join("codemode-workspace");
    let ws_copy = tmp.join("ws");
    let cm_cache = tmp.join("cache");
    copy_ws_dir(&ws_src, &ws_copy);

    let script = r#"
///|
#export_name("skill_run")
pub fn skill_run(x : Int32) -> Int32 {
  x + 9
}
"#;
    let cm1 = CodeModeEngine::new(&ws_copy, &cm_cache, "moon", None).expect("cm1 init");
    let built = cm1.run_script_jit(script, 4, 100_000).expect("cm1 build");
    assert!(built.ok && built.return_value == 13);
    drop(cm1);

    // Inject ephemeral build artifacts and a directory symlink cycle inside src/runner.
    std::fs::create_dir_all(ws_copy.join("src").join("_build")).unwrap();
    std::fs::write(ws_copy.join("src").join("_build").join("ephemeral.tmp"), b"noise").unwrap();
    let mbti_path = ws_copy.join("src").join("runner").join("pkg.generated.mbti");
    let mut mbti = std::fs::read_to_string(&mbti_path).unwrap_or_default();
    mbti.push_str("\n// ephemeral change\n");
    std::fs::write(&mbti_path, mbti).unwrap();
    #[cfg(unix)]
    {
        let cycle = ws_copy.join("src").join("runner").join("cycle_link");
        let _ = std::fs::remove_file(&cycle);
        std::os::unix::fs::symlink("..", &cycle).unwrap();
    }

    let cm2 =
        CodeModeEngine::new(&ws_copy, &cm_cache, "/nonexistent/moon_binary", None).expect("cm2 init");
    let diag = cm2.check_and_distill(script).expect("offline check_and_distill");
    assert!(diag.ok && diag.check_latency_ms == 0.0);
    let hit = cm2.run_script_jit(script, 4, 100_000).expect("offline jit hit");
    assert!(hit.ok && hit.cache_hit && hit.return_value == 13);

    let _ = std::fs::remove_dir_all(&tmp);
}
