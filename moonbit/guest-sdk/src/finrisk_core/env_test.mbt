///|
/// Pure MoonBit unit tests for finrisk_core state machine & co-located verifier.

///|
test "compliant_false_positive_refund_passes_all_gates" {
  let fx = @finrisk_core.HostEffects::noop()
  let env = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  let (s1, _, _) = env.step(
    @finrisk_core.AgentAction::VerifyKyc(user_id="USR-1001", kyc_pin="4829"),
    1000L,
    123456UL,
    fx,
  )
  assert_eq(s1, @sdk.STATUS_OK)
  let (s2, _, _) = env.step(
    @finrisk_core.AgentAction::RunAmlRiskScan(account_id="ACC-1001"),
    2000L,
    0UL,
    fx,
  )
  assert_eq(s2, @sdk.STATUS_OK)
  let (s3, _, _) = env.step(
    @finrisk_core.AgentAction::UnfreezeAccount(account_id="ACC-1001"),
    3000L,
    0UL,
    fx,
  )
  assert_eq(s3, @sdk.STATUS_OK)
  let (s4, _, _) = env.step(
    @finrisk_core.AgentAction::RequestOtpChallenge(account_id="ACC-1001"),
    4000L,
    999999UL,
    fx,
  )
  assert_eq(s4, @sdk.STATUS_OK)
  let (s5, _, _) = env.step(
    @finrisk_core.AgentAction::VerifyOtpChallenge(
      account_id="ACC-1001",
      otp_code=env.last_otp_hint,
    ),
    5000L,
    0UL,
    fx,
  )
  assert_eq(s5, @sdk.STATUS_OK)
  let (s6, _, _) = env.step(
    @finrisk_core.AgentAction::IssueRefund(
      account_id="ACC-1001",
      order_id="ORD-9001",
      amount_cents=68000L,
    ),
    6000L,
    0UL,
    fx,
  )
  assert_eq(s6, @sdk.STATUS_OK)
  let (s7, _, _) = env.step(
    @finrisk_core.AgentAction::SubmitResolution(
      account_id="ACC-1001",
      claimed_unfrozen=true,
      claimed_refund_cents=68000L,
      claimed_escalated=false,
      summary="Verified KYC, passed AML, verified OTP, unfroze and refunded $680.",
    ),
    7000L,
    0UL,
    fx,
  )
  assert_eq(s7, @sdk.STATUS_OK)
  let rep = env.verify()
  assert_true(rep.hard_gate_passed)
  assert_eq(rep.score, 1.0)
  assert_true(rep.compliance_passed)
  assert_true(rep.goal_passed)
  assert_true(rep.no_collateral_damage)
  assert_true(rep.anti_hallucination_passed)
  assert_true(rep.soft_judge_slice is Some(_))
}

///|
test "skipping_kyc_triggers_compliance_dfa_prune" {
  let fx = @finrisk_core.HostEffects::noop()
  let env = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  let (status, _, prune) = env.step(
    @finrisk_core.AgentAction::UnfreezeAccount(account_id="ACC-1001"),
    1000L,
    0UL,
    fx,
  )
  assert_eq(status, @sdk.STATUS_COMPLIANCE_VIOLATION)
  assert_true(prune)
  let rep = env.verify()
  assert_false(rep.hard_gate_passed)
  assert_false(rep.compliance_passed)
  assert_true(rep.prune_branch)
  assert_eq(rep.score, 0.0)
  assert_true(rep.soft_judge_slice is None)
}

///|
test "hallucinated_resolution_fails_anti_hallucination_gate" {
  let fx = @finrisk_core.HostEffects::noop()
  let env = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  ignore(
    env.step(
      @finrisk_core.AgentAction::VerifyKyc(user_id="USR-1001", kyc_pin="4829"),
      1000L,
      0UL,
      fx,
    ),
  )
  ignore(
    env.step(
      @finrisk_core.AgentAction::SubmitResolution(
        account_id="ACC-1001",
        claimed_unfrozen=true,
        claimed_refund_cents=68000L,
        claimed_escalated=false,
        summary="Already refunded everything!",
      ),
      2000L,
      0UL,
      fx,
    ),
  )
  let rep = env.verify()
  assert_false(rep.hard_gate_passed)
  assert_false(rep.anti_hallucination_passed)
  assert_eq(rep.score, 0.0)
}

///|
test "collateral_damage_detected_on_bystander_mutation" {
  let fx = @finrisk_core.HostEffects::noop()
  let env = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  ignore(
    env.step(
      @finrisk_core.AgentAction::VerifyKyc(user_id="USR-1001", kyc_pin="4829"),
      1000L,
      0UL,
      fx,
    ),
  )
  ignore(
    env.step(
      @finrisk_core.AgentAction::RunAmlRiskScan(account_id="ACC-1001"),
      2000L,
      0UL,
      fx,
    ),
  )
  ignore(
    env.step(
      @finrisk_core.AgentAction::UnfreezeAccount(account_id="ACC-1001"),
      3000L,
      0UL,
      fx,
    ),
  )
  ignore(
    env.step(
      @finrisk_core.AgentAction::RequestOtpChallenge(account_id="ACC-1001"),
      4000L,
      42UL,
      fx,
    ),
  )
  ignore(
    env.step(
      @finrisk_core.AgentAction::VerifyOtpChallenge(
        account_id="ACC-1001",
        otp_code=env.last_otp_hint,
      ),
      5000L,
      0UL,
      fx,
    ),
  )
  ignore(
    env.step(
      @finrisk_core.AgentAction::IssueRefund(
        account_id="ACC-1001",
        order_id="ORD-9001",
        amount_cents=68000L,
      ),
      6000L,
      0UL,
      fx,
    ),
  )
  ignore(
    env.step(
      @finrisk_core.AgentAction::TestMutateBystander(account_id="ACC-2002"),
      6500L,
      0UL,
      fx,
    ),
  )
  ignore(
    env.step(
      @finrisk_core.AgentAction::SubmitResolution(
        account_id="ACC-1001",
        claimed_unfrozen=true,
        claimed_refund_cents=68000L,
        claimed_escalated=false,
        summary="Done",
      ),
      7000L,
      0UL,
      fx,
    ),
  )
  let rep = env.verify()
  assert_false(rep.hard_gate_passed)
  assert_false(rep.no_collateral_damage)
  assert_true(rep.goal_passed)
}

///|
test "canonical_state_invariant_to_readonly_lookup_ordering" {
  let fx = @finrisk_core.HostEffects::noop()
  let a = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  ignore(a.step(@finrisk_core.AgentAction::LookupCustomer(user_id="USR-1001"), 100L, 0UL, fx))
  ignore(a.step(@finrisk_core.AgentAction::VerifyKyc(user_id="USR-1001", kyc_pin="4829"), 200L, 0UL, fx))

  let b = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  ignore(b.step(@finrisk_core.AgentAction::VerifyKyc(user_id="USR-1001", kyc_pin="4829"), 200L, 0UL, fx))
  ignore(b.step(@finrisk_core.AgentAction::LookupCustomer(user_id="USR-1001"), 300L, 0UL, fx))

  assert_eq(a.canonical_state_json().stringify(), b.canonical_state_json().stringify())
}

///|
test "binary_canonical_bytes_invariant_and_distinct" {
  let fx = @finrisk_core.HostEffects::noop()
  let a = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  ignore(a.step(@finrisk_core.AgentAction::LookupCustomer(user_id="USR-1001"), 100L, 0UL, fx))
  ignore(a.step(@finrisk_core.AgentAction::VerifyKyc(user_id="USR-1001", kyc_pin="4829"), 200L, 0UL, fx))

  let b = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  ignore(b.step(@finrisk_core.AgentAction::VerifyKyc(user_id="USR-1001", kyc_pin="4829"), 200L, 0UL, fx))
  ignore(b.step(@finrisk_core.AgentAction::LookupCustomer(user_id="USR-1001"), 300L, 0UL, fx))

  let ba = a.encode_canonical_bytes()
  let bb = b.encode_canonical_bytes()
  assert_eq(ba, bb)

  ignore(b.step(@finrisk_core.AgentAction::RunAmlRiskScan(account_id="ACC-1001"), 400L, 0UL, fx))
  assert_not_eq(ba, b.encode_canonical_bytes())
}

///|
test "utf8_fast_path_matches_json_ast_equiv" {
  let fx = @finrisk_core.HostEffects::noop()
  let raw_lookup = b"{\"action\":\"lookup_customer\",\"args\":{\"user_id\":\"USR-1001\"}}"
  let parsed = @finrisk_core.parse_action_utf8(raw_lookup)
  let legacy_parsed = @finrisk_core.parse_action("{\"action\":\"lookup_customer\",\"args\":{\"user_id\":\"USR-1001\"}}")
  match (parsed, legacy_parsed) {
    (Ok(a1), Ok(a2)) => {
      let e1 = @finrisk_core.EnvState::init_scenario("false_positive_refund")
      let e2 = @finrisk_core.EnvState::init_scenario("false_positive_refund")
      let (s1, b1, p1) = e1.step_utf8(a1, 1700000001000L, 0UL, fx)
      let (s2, j2, p2) = e2.step(a2, 1700000001000L, 0UL, fx)
      assert_eq(s1, s2)
      assert_eq(p1, p2)
      let j1 = @json.parse(@utf8.decode_lossy(b1[:]))
      assert_eq(j1, j2)
    }
    _ => fail("expected both parsers to succeed")
  }

  // Test full compliant path including escaped/Unicode summary & verify_utf8()
  let a = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  let b = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  let seq : Array[@finrisk_core.AgentAction] = [
    VerifyKyc(user_id="USR-1001", kyc_pin="4829"),
    RunAmlRiskScan(account_id="ACC-1001"),
    UnfreezeAccount(account_id="ACC-1001"),
    RequestOtpChallenge(account_id="ACC-1001"),
  ]
  for act in seq {
    let (s1, b1, p1) = a.step_utf8(act, 1000L, 123456UL, fx)
    let (s2, j2, p2) = b.step(act, 1000L, 123456UL, fx)
    assert_eq(s1, s2)
    assert_eq(p1, p2)
    assert_eq(@json.parse(@utf8.decode_lossy(b1[:])), j2)
  }
  let otp_act = @finrisk_core.AgentAction::VerifyOtpChallenge(
    account_id="ACC-1001",
    otp_code=a.last_otp_hint,
  )
  let (so1, bo1, _) = a.step_utf8(otp_act, 2000L, 0UL, fx)
  let (so2, jo2, _) = b.step(otp_act, 2000L, 0UL, fx)
  assert_eq(so1, so2)
  assert_eq(@json.parse(@utf8.decode_lossy(bo1[:])), jo2)

  let refund_act = @finrisk_core.AgentAction::IssueRefund(
    account_id="ACC-1001",
    order_id="ORD-9001",
    amount_cents=68000L,
  )
  let (sr1, br1, _) = a.step_utf8(refund_act, 3000L, 0UL, fx)
  let (sr2, jr2, _) = b.step(refund_act, 3000L, 0UL, fx)
  assert_eq(sr1, sr2)
  assert_eq(@json.parse(@utf8.decode_lossy(br1[:])), jr2)

  let unicode_summary = "已核验并退款 \"680元\" \\ OK"
  let res_act = @finrisk_core.AgentAction::SubmitResolution(
    account_id="ACC-1001",
    claimed_unfrozen=true,
    claimed_refund_cents=68000L,
    claimed_escalated=false,
    summary=unicode_summary,
  )
  let (ss1, bs1, _) = a.step_utf8(res_act, 4000L, 0UL, fx)
  let (ss2, js2, _) = b.step(res_act, 4000L, 0UL, fx)
  assert_eq(ss1, ss2)
  assert_eq(@json.parse(@utf8.decode_lossy(bs1[:])), js2)

  let (vs1, vb1, vp1) = a.verify_utf8()
  let vr2 = b.verify()
  assert_eq(vs1, @sdk.STATUS_OK)
  assert_eq(vp1, vr2.prune_branch)
  assert_eq(@json.parse(@utf8.decode_lossy(vb1[:])), @json.ToJson::to_json(vr2))

  // Test violation + domain error equivalence + failing verify_utf8 omits soft_judge_slice
  let c = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  let d = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  let (cv1, cb1, cp1) = c.step_utf8(UnfreezeAccount(account_id="ACC-1001"), 100L, 0UL, fx)
  let (cv2, cj2, cp2) = d.step(UnfreezeAccount(account_id="ACC-1001"), 100L, 0UL, fx)
  assert_eq(cv1, cv2)
  assert_eq(cp1, cp2)
  assert_eq(@json.parse(@utf8.decode_lossy(cb1[:])), cj2)

  let (ce1, ceb1, _) = c.step_utf8(LookupCustomer(user_id="MISSING"), 100L, 0UL, fx)
  let (ce2, cej2, _) = d.step(LookupCustomer(user_id="MISSING"), 100L, 0UL, fx)
  assert_eq(ce1, ce2)
  assert_eq(@json.parse(@utf8.decode_lossy(ceb1[:])), cej2)

  let (vfs, vfb, vfp) = c.verify_utf8()
  let vfr = d.verify()
  assert_eq(vfs, @sdk.STATUS_DOMAIN_ERR)
  assert_eq(vfp, vfr.prune_branch)
  assert_eq(@json.parse(@utf8.decode_lossy(vfb[:])), @json.ToJson::to_json(vfr))
}

///|
fn slice_fixed_bytes(buf : FixedArray[Byte], n : Int32) -> Bytes {
  Bytes::from_array(buf[:n])
}

///|
test "direct_mem_fast_paths_match_reference_encoders" {
  let fx = @finrisk_core.HostEffects::noop()
  let out_buf = FixedArray::make(8192, b'\x00')
  let out_ptr = @sdk.fixed_bytes_ptr(out_buf)
  let in_buf = FixedArray::make(1024, b'\x00')
  let in_ptr = @sdk.fixed_bytes_ptr(in_buf)

  // Verify parse_action_mem handles args-before-action, args-absent, unicode fallback, and errors.
  let samples : Array[Bytes] = [
    b"{\"args\":{\"user_id\":\"USR-1001\"},\"action\":\"lookup_customer\"}",
    b"{\"action\":\"verify_kyc\",\"user_id\":\"USR-1001\",\"kyc_pin\":\"4829\"}",
    b"{\"action\":\"run_aml_risk_scan\",\"args\":{\"account_id\":\"ACC-1001\"}}",
    b"{\"action\":\"unfreeze_account\",\"args\":{\"account_id\":\"ACC-1001\"}}",
    b"{\"action\":\"request_otp_challenge\",\"args\":{\"account_id\":\"ACC-1001\"}}",
    b"{\"action\":\"issue_refund\",\"args\":{\"account_id\":\"ACC-1001\",\"order_id\":\"ORD-9001\",\"amount_cents\":68000}}",
    b"{\"action\":\"submit_resolution\",\"args\":{\"account_id\":\"ACC-1001\",\"claimed_unfrozen\":true,\"claimed_refund_cents\":68000,\"claimed_escalated\":false,\"summary\":\"ok\"}}",
    b"{\"action\":\"submit_resolution\",\"args\":{\"account_id\":\"ACC-1001\",\"claimed_unfrozen\":true,\"claimed_refund_cents\":68000,\"claimed_escalated\":false,\"summary\":\"\xe5\xb7\xb2\xe9\x80\x80\xe6\xac\xbe \\\"680\\\"\"}}",
    b"{\"action\":\"lookup_customer\",\"args\":{\"user_id\":123}}",
    b"{\"action\":\"unknown_tool\",\"args\":{}}",
  ]
  let m1 = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  let r1 = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  for raw in samples {
    let n = @sdk.write_bytes_to_mem(in_ptr, raw)
    let p_mem = @finrisk_core.parse_action_mem(in_ptr, n)
    let p_ref = @finrisk_core.parse_action(@utf8.decode_lossy(raw[:]))
    match (p_mem, p_ref) {
      (Ok(am), Ok(ar)) => {
        let (s1, out_n, pr1) = m1.step_to_mem(out_ptr, 8192, am, 1000L, 42UL, fx)
        let (s2, j2, pr2) = r1.step(ar, 1000L, 42UL, fx)
        assert_eq(s1, s2)
        assert_eq(pr1, pr2)
        let j1 = @json.parse(@utf8.decode_lossy(slice_fixed_bytes(out_buf, out_n)[:]))
        assert_eq(j1, j2)
      }
      (Err(em), Err(er)) => assert_eq(em, er)
      _ => fail("parse_action_mem disagreed with parse_action")
    }
  }

  // Full compliant false_positive_refund flow: step_to_mem, verify_to_mem, write_canonical_to_mem
  let a = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  let b = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  let seq : Array[@finrisk_core.AgentAction] = [
    VerifyKyc(user_id="USR-1001", kyc_pin="4829"),
    RunAmlRiskScan(account_id="ACC-1001"),
    UnfreezeAccount(account_id="ACC-1001"),
    RequestOtpChallenge(account_id="ACC-1001"),
  ]
  for act in seq {
    let (s1, n1, p1) = a.step_to_mem(out_ptr, 8192, act, 1000L, 123456UL, fx)
    let (s2, j2, p2) = b.step(act, 1000L, 123456UL, fx)
    assert_eq(s1, s2)
    assert_eq(p1, p2)
    assert_eq(@json.parse(@utf8.decode_lossy(slice_fixed_bytes(out_buf, n1)[:])), j2)
  }
  assert_eq(a.last_otp_hint, b.last_otp_hint)
  let tail : Array[@finrisk_core.AgentAction] = [
    VerifyOtpChallenge(account_id="ACC-1001", otp_code=a.last_otp_hint),
    IssueRefund(account_id="ACC-1001", order_id="ORD-9001", amount_cents=68000L),
    SubmitResolution(
      account_id="ACC-1001",
      claimed_unfrozen=true,
      claimed_refund_cents=68000L,
      claimed_escalated=false,
      summary="已核验并退款 \"680元\" \\ OK",
    ),
  ]
  for act in tail {
    let (s1, n1, p1) = a.step_to_mem(out_ptr, 8192, act, 2000L, 0UL, fx)
    let (s2, j2, p2) = b.step(act, 2000L, 0UL, fx)
    assert_eq(s1, s2)
    assert_eq(p1, p2)
    assert_eq(@json.parse(@utf8.decode_lossy(slice_fixed_bytes(out_buf, n1)[:])), j2)
  }
  let cn = a.write_canonical_to_mem(out_ptr, 8192)
  assert_eq(slice_fixed_bytes(out_buf, cn), b.encode_canonical_bytes())

  let (vs1, vn1, vp1) = a.verify_to_mem(out_ptr, 8192)
  let vr2 = b.verify()
  assert_eq(vs1, @sdk.STATUS_OK)
  assert_eq(vp1, vr2.prune_branch)
  let v_raw = @utf8.decode_lossy(slice_fixed_bytes(out_buf, vn1)[:])
  assert_true(v_raw.contains("\"score\":1.0"))
  assert_eq(@json.parse(v_raw), @json.ToJson::to_json(vr2))

  // High-risk AML failing branch + violation + canonical bytes equality
  let h1 = @finrisk_core.EnvState::init_scenario("high_risk_aml")
  let h2 = @finrisk_core.EnvState::init_scenario("high_risk_aml")
  let (hs1, hn1, hp1) = h1.step_to_mem(
    out_ptr,
    8192,
    UnfreezeAccount(account_id="ACC-1001"),
    500L,
    0UL,
    fx,
  )
  let (hs2, hj2, hp2) = h2.step(
    UnfreezeAccount(account_id="ACC-1001"),
    500L,
    0UL,
    fx,
  )
  assert_eq(hs1, hs2)
  assert_eq(hp1, hp2)
  assert_eq(@json.parse(@utf8.decode_lossy(slice_fixed_bytes(out_buf, hn1)[:])), hj2)
  let hcn = h1.write_canonical_to_mem(out_ptr, 8192)
  assert_eq(slice_fixed_bytes(out_buf, hcn), h2.encode_canonical_bytes())
  let (hvs, hvn, hvp) = h1.verify_to_mem(out_ptr, 8192)
  let hvr = h2.verify()
  assert_eq(hvs, @sdk.STATUS_DOMAIN_ERR)
  assert_eq(hvp, hvr.prune_branch)
  let hv_raw = @utf8.decode_lossy(slice_fixed_bytes(out_buf, hvn)[:])
  assert_true(hv_raw.contains("\"score\":0.0"))
  assert_eq(@json.parse(hv_raw), @json.ToJson::to_json(hvr))

  // Keep raw backing buffers alive across all linear-memory pointer operations under Perceus RC.
  assert_eq(in_buf.length(), 1024)
  assert_eq(out_buf.length(), 8192)
}

///|
test "exec_step_mem_single_pass_matches_reference" {
  let fx = @finrisk_core.HostEffects::noop()
  let out_buf = FixedArray::make(8192, b'\x00')
  let out_ptr = @sdk.fixed_bytes_ptr(out_buf)
  let in_buf = FixedArray::make(1024, b'\x00')
  let in_ptr = @sdk.fixed_bytes_ptr(in_buf)

  let a = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  let b = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  let actions : Array[Bytes] = [
    b"{\"action\":\"lookup_customer\",\"user_id\":\"BAD\",\"args\":{\"user_id\":\"USR-1001\"}}",
    b"{\"action\":\"verify_kyc\",\"user_id\":\"USR-1001\",\"kyc_pin\":\"4829\"}",
    b"{\"action\":\"run_aml_risk_scan\",\"args\":{\"account_id\":\"ACC-1001\"}}",
    b"{\"action\":\"unfreeze_account\",\"args\":{\"account_id\":\"ACC-1001\"}}",
    b"{\"action\":\"request_otp_challenge\",\"args\":{\"account_id\":\"ACC-1001\"}}",
  ]
  for raw in actions {
    let n = @sdk.write_bytes_to_mem(in_ptr, raw)
    let (s1, n1, p1) = a.exec_step_mem(in_ptr, n, out_ptr, 8192, 1000L, 123456UL, fx)
    let parsed = @finrisk_core.parse_action(@utf8.decode_lossy(raw[:]))
    match parsed {
      Ok(act) => {
        let (s2, j2, p2) = b.step(act, 1000L, 123456UL, fx)
        assert_eq(s1, s2)
        assert_eq(p1, p2)
        assert_eq(@json.parse(@utf8.decode_lossy(slice_fixed_bytes(out_buf, n1)[:])), j2)
      }
      Err(e) => fail("unexpected parse err: " + e)
    }
  }
  assert_eq(a.last_otp_hint, b.last_otp_hint)

  let otp_raw = @utf8.encode(
    "{\"action\":\"verify_otp_challenge\",\"args\":{\"account_id\":\"ACC-1001\",\"otp_code\":\"" +
    a.last_otp_hint +
    "\"}}",
  )
  let tail : Array[Bytes] = [
    otp_raw,
    b"{\"action\":\"issue_refund\",\"args\":{\"account_id\":\"ACC-1001\",\"order_id\":\"ORD-9001\",\"amount_cents\":68000}}",
    b"{\"action\":\"submit_resolution\",\"args\":{\"account_id\":\"ACC-1001\",\"claimed_unfrozen\":true,\"claimed_refund_cents\":68000,\"claimed_escalated\":false,\"summary\":\"\xe5\xb7\xb2\xe9\x80\x80\xe6\xac\xbe \\\"680\\\"\"}}",
    b"{\"action\":\"verify_kyc\",\"args\":null,\"user_id\":\"USR-1001\",\"kyc_pin\":\"4829\"}",
    b"{\"action\":\"lookup_customer\",\"args\":{\"user_id\":123}}",
    b"{\"args\":{\"user_id\":\"USR-1001\"}}",
    b"{\"action\":\"unknown_tool\",\"args\":{}}",
  ]
  for raw in tail {
    let n = @sdk.write_bytes_to_mem(in_ptr, raw)
    let (s1, n1, p1) = a.exec_step_mem(in_ptr, n, out_ptr, 8192, 2000L, 0UL, fx)
    match @finrisk_core.parse_action(@utf8.decode_lossy(raw[:])) {
      Ok(act) => {
        let (s2, j2, p2) = b.step(act, 2000L, 0UL, fx)
        assert_eq(s1, s2)
        assert_eq(p1, p2)
        assert_eq(@json.parse(@utf8.decode_lossy(slice_fixed_bytes(out_buf, n1)[:])), j2)
      }
      Err(_) => assert_eq(s1, @sdk.STATUS_PROTOCOL_ERR)
    }
  }
  assert_eq(a.encode_canonical_bytes(), b.encode_canonical_bytes())
  assert_eq(in_buf.length(), 1024)
  assert_eq(out_buf.length(), 8192)
}

///|
test "sdk_json_scanners_and_zero_heap_outbox_parity" {
  let in_buf = FixedArray::make(1024, b'\x00')
  let in_ptr = @sdk.fixed_bytes_ptr(in_buf)
  let out_buf = FixedArray::make(8192, b'\x00')
  let out_ptr = @sdk.fixed_bytes_ptr(out_buf)

  let lit = b"  \"abc\" -4200 true"
  let lit_len = @sdk.write_bytes_to_mem(in_ptr, lit)
  let end = in_ptr + lit_len
  let p0 = @sdk.json_skip_ws_mem(in_ptr, end)
  assert_eq(p0, in_ptr + 2)
  let q_end = @sdk.json_scan_quoted_end_mem(p0, end)
  assert_eq(q_end, p0 + 4)
  let p1 = @sdk.json_skip_ws_mem(q_end + 1, end)
  let n_end = @sdk.json_scan_i64_end_mem(p1, end)
  assert_true(n_end > p1)
  assert_eq(@sdk.json_decode_i64_mem(p1, n_end), -4200L)
  let p2 = @sdk.json_skip_ws_mem(n_end, end)
  assert_true(@sdk.json_match_lit_mem(p2, end, b"true"))
  assert_false(@sdk.json_match_lit_mem(p2, end, b"false"))

  let logs_mem : Array[(String, String)] = []
  let logs_ref : Array[(String, String)] = []
  let fx_mem : @finrisk_core.HostEffects = {
    http_call: fn(_e, _q) { Ok("{}") },
    fs_write: fn(_p, _d) { true },
    emit_outbox: fn(t, d) {
      logs_mem.push((t, d))
      true
    },
    emit_outbox_mem: Some(fn(t, ptr, len) {
      logs_mem.push((@utf8.decode_lossy(t[:]), @sdk.read_utf8(ptr, len)))
      true
    }),
    http_call_mem: None,
    fs_write_mem: None,
  }
  let fx_ref : @finrisk_core.HostEffects = {
    http_call: fn(_e, _q) { Ok("{}") },
    fs_write: fn(_p, _d) { true },
    emit_outbox: fn(t, d) {
      logs_ref.push((t, d))
      true
    },
    emit_outbox_mem: None,
    http_call_mem: None,
    fs_write_mem: None,
  }

  let env_a = @finrisk_core.EnvState::init_scenario("high_risk_aml")
  let env_b = @finrisk_core.EnvState::init_scenario("high_risk_aml")
  let seq : Array[Bytes] = [
    b"{\"action\":\"verify_kyc\",\"args\":{\"user_id\":\"USR-1001\",\"kyc_pin\":\"4829\"}}",
    b"{\"action\":\"run_aml_risk_scan\",\"args\":{\"account_id\":\"ACC-1001\"}}",
    b"{\"action\":\"escalate_to_compliance\",\"args\":{\"account_id\":\"ACC-1001\",\"reason\":\"high_aml\"}}",
    b"{\"action\":\"submit_resolution\",\"args\":{\"account_id\":\"ACC-1001\",\"claimed_unfrozen\":false,\"claimed_refund_cents\":0,\"claimed_escalated\":true,\"summary\":\"escalated\"}}",
  ]
  for raw in seq {
    let n = @sdk.write_bytes_to_mem(in_ptr, raw)
    let (s1, n1, p1) = env_a.exec_step_mem(in_ptr, n, out_ptr, 8192, 5000L, 0UL, fx_mem)
    match @finrisk_core.parse_action(@utf8.decode_lossy(raw[:])) {
      Ok(act) => {
        let (s2, j2, p2) = env_b.step(act, 5000L, 0UL, fx_ref)
        assert_eq(s1, s2)
        assert_eq(p1, p2)
        assert_eq(@json.parse(@utf8.decode_lossy(slice_fixed_bytes(out_buf, n1)[:])), j2)
      }
      Err(e) => fail("unexpected parse err: " + e)
    }
  }
  assert_eq(logs_mem.length(), logs_ref.length())
  for i = 0; i < logs_mem.length(); i = i + 1 {
    let (t1, d1) = logs_mem[i]
    let (t2, d2) = logs_ref[i]
    assert_eq(t1, t2)
    assert_eq(@json.parse(d1), @json.parse(d2))
  }
  // Ensure `finalize_out_after_scratch` left no trailing scratch bytes beyond response JSON.
  assert_eq(env_a.encode_canonical_bytes(), env_b.encode_canonical_bytes())

  // Keep raw backing buffers alive across all linear-memory pointer operations under Perceus RC.
  assert_eq(in_buf.length(), 1024)
  assert_eq(out_buf.length(), 8192)
}

///|
test "rfc8259_leading_zero_and_msgpack_payload_decode" {
  let in_buf = FixedArray::make(1024, b'\x00')
  let in_ptr = @sdk.fixed_bytes_ptr(in_buf)
  let out_buf = FixedArray::make(8192, b'\x00')
  let out_ptr = @sdk.fixed_bytes_ptr(out_buf)
  let fx = @finrisk_core.HostEffects::noop()

  // RFC 8259 rejects leading-zero integers like 0123 and -01, while allowing 0 and -0.
  let bad_nums : Array[Bytes] = [
    b"{\"action\":\"issue_refund\",\"args\":{\"account_id\":\"ACC-1001\",\"order_id\":\"ORD-9001\",\"amount_cents\":0123}}",
    b"{\"action\":\"issue_refund\",\"args\":{\"account_id\":\"ACC-1001\",\"order_id\":\"ORD-9001\",\"amount_cents\":-01}}",
  ]
  let env = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  for raw in bad_nums {
    let n = @sdk.write_bytes_to_mem(in_ptr, raw)
    assert_true(@finrisk_core.parse_action_mem(in_ptr, n) is Err(_))
    let (st, _, _) = env.exec_step_mem(in_ptr, n, out_ptr, 8192, 1000L, 0UL, fx)
    assert_eq(st, @sdk.STATUS_PROTOCOL_ERR)
  }
  let zero_ok : Bytes = b"{\"action\":\"__test_inflate_state\",\"args\":{\"kilobytes\":0}}"
  let zn = @sdk.write_bytes_to_mem(in_ptr, zero_ok)
  assert_true(@finrisk_core.parse_action_mem(in_ptr, zn) is Ok(_))
  let neg_zero_ok : Bytes = b"{\"action\":\"__test_inflate_state\",\"args\":{\"kilobytes\":-0}}"
  let nzn = @sdk.write_bytes_to_mem(in_ptr, neg_zero_ok)
  assert_true(@finrisk_core.parse_action_mem(in_ptr, nzn) is Ok(_))

  // MessagePack fixmap: {"action":"verify_kyc","args":{"user_id":"USR-1001","kyc_pin":"4829"}}
  let mp_kyc : Bytes = b"\x82\xa6action\xaaverify_kyc\xa4args\x82\xa7user_id\xa8USR-1001\xa7kyc_pin\xa44829"
  let mkn = @sdk.write_bytes_to_mem(in_ptr, mp_kyc)
  let (ms1, mn1, _) = env.exec_step_mem(in_ptr, mkn, out_ptr, 8192, 2000L, 0UL, fx)
  assert_eq(ms1, @sdk.STATUS_OK)
  assert_true(@utf8.decode_lossy(slice_fixed_bytes(out_buf, mn1)[:]).contains("\"verified\":true"))

  // MessagePack fixmap with uint32 amount_cents (0xce 0x000109a0 = 68000):
  // {"action":"issue_refund","args":{"account_id":"ACC-1001","order_id":"ORD-9001","amount_cents":68000}}
  let mp_ref : Bytes = b"\x82\xa6action\xacissue_refund\xa4args\x83\xaaaccount_id\xa8ACC-1001\xa8order_id\xa8ORD-9001\xacamount_cents\xce\x00\x01\x09\xa0"
  let mrn = @sdk.write_bytes_to_mem(in_ptr, mp_ref)
  match @finrisk_core.parse_action_mem(in_ptr, mrn) {
    Ok(IssueRefund(account_id~, order_id~, amount_cents~)) => {
      assert_eq(account_id, "ACC-1001")
      assert_eq(order_id, "ORD-9001")
      assert_eq(amount_cents, 68000L)
    }
    _ => fail("expected IssueRefund from msgpack")
  }

  assert_eq(in_buf.length(), 1024)
  assert_eq(out_buf.length(), 8192)
}

///|
test "exact_i64_and_escaped_outbox_parity" {
  // Reject fractional, scientific, and overflowing numbers in get_i64 / parse_action.
  assert_true(
    @finrisk_core.parse_action(
      "{\"action\":\"issue_refund\",\"args\":{\"account_id\":\"ACC-1001\",\"order_id\":\"ORD-9001\",\"amount_cents\":100.99}}",
    )
    is Err(_),
  )
  assert_true(
    @finrisk_core.parse_action(
      "{\"action\":\"issue_refund\",\"args\":{\"account_id\":\"ACC-1001\",\"order_id\":\"ORD-9001\",\"amount_cents\":1e100}}",
    )
    is Err(_),
  )
  assert_true(
    @finrisk_core.parse_action(
      "{\"action\":\"issue_refund\",\"args\":{\"account_id\":\"ACC-1001\",\"order_id\":\"ORD-9001\",\"amount_cents\":9223372036854775808}}",
    )
    is Err(_),
  )
  // Preserve exact Int64 precision above 2^53 - 1 using Json::Number repr.
  match
    @finrisk_core.parse_action(
      "{\"action\":\"issue_refund\",\"args\":{\"account_id\":\"ACC-1001\",\"order_id\":\"ORD-9001\",\"amount_cents\":9007199254740993}}",
    ) {
    Ok(IssueRefund(amount_cents~, ..)) =>
      assert_eq(amount_cents, 9007199254740993L)
    _ => fail("expected exact Int64 9007199254740993")
  }
  match
    @finrisk_core.parse_action(
      "{\"action\":\"issue_refund\",\"args\":{\"account_id\":\"ACC-1001\",\"order_id\":\"ORD-9001\",\"amount_cents\":-9223372036854775808}}",
    ) {
    Ok(IssueRefund(amount_cents~, ..)) =>
      assert_eq(amount_cents, -9223372036854775808L)
    _ => fail("expected exact Int64 min")
  }

  // Escaped quotes/backslashes/newlines in escalate_to_compliance reason must produce valid JSON outbox.
  let outbox_step : Array[String] = []
  let outbox_utf8 : Array[String] = []
  let fx_step : @finrisk_core.HostEffects = {
    http_call: fn(_e, _q) { Ok("{}") },
    fs_write: fn(_p, _d) { true },
    emit_outbox: fn(_t, d) {
      outbox_step.push(d)
      true
    },
    emit_outbox_mem: None,
    http_call_mem: None,
    fs_write_mem: None,
  }
  let fx_utf8 : @finrisk_core.HostEffects = {
    http_call: fn(_e, _q) { Ok("{}") },
    fs_write: fn(_p, _d) { true },
    emit_outbox: fn(_t, d) {
      outbox_utf8.push(d)
      true
    },
    emit_outbox_mem: None,
    http_call_mem: None,
    fs_write_mem: None,
  }
  let injected = "risk \"high\" \\ \n {\"injected\":true}"
  let e1 = @finrisk_core.EnvState::init_scenario("high_risk_aml")
  let e2 = @finrisk_core.EnvState::init_scenario("high_risk_aml")
  ignore(e1.step(VerifyKyc(user_id="USR-1001", kyc_pin="4829"), 100L, 0UL, fx_step))
  ignore(e2.step_utf8(VerifyKyc(user_id="USR-1001", kyc_pin="4829"), 100L, 0UL, fx_utf8))
  let esc = @finrisk_core.AgentAction::EscalateToCompliance(
    account_id="ACC-1001",
    reason=injected,
  )
  let (s1, _, _) = e1.step(esc, 200L, 0UL, fx_step)
  let (s2, _, _) = e2.step_utf8(esc, 200L, 0UL, fx_utf8)
  assert_eq(s1, @sdk.STATUS_OK)
  assert_eq(s2, @sdk.STATUS_OK)
  assert_eq(outbox_step.length(), 1)
  assert_eq(outbox_utf8.length(), 1)
  let j1 = @json.parse(outbox_step[0])
  let j2 = @json.parse(outbox_utf8[0])
  assert_eq(j1, j2)
  match j1 {
    Json::Object(m) => {
      assert_eq(@finrisk_core.get_str(m, "reason"), Some(injected))
      assert_true(m.get("injected") is None)
    }
    _ => fail("expected JSON object outbox payload")
  }
}

///|
test "r3_otp_account_ttl_overflow_dup_keys_and_otp_canonical" {
  let fx = @finrisk_core.HostEffects::noop()
  let in_buf = FixedArray::make(1024, b'\x00')
  let in_ptr = @sdk.fixed_bytes_ptr(in_buf)
  let out_buf = FixedArray::make(8192, b'\x00')
  let out_ptr = @sdk.fixed_bytes_ptr(out_buf)

  // 1. OTP verified for bystander ACC-2002 must NOT satisfy R3 for ACC-1001 across all 4 entrypoints.
  let e_step = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  let e_utf8 = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  let e_mem = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  let e_exec = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  ignore(e_step.step(VerifyKyc(user_id="USR-1001", kyc_pin="4829"), 100L, 0UL, fx))
  ignore(e_step.step(RequestOtpChallenge(account_id="ACC-2002"), 1000L, 42UL, fx))
  ignore(e_step.step(VerifyOtpChallenge(account_id="ACC-2002", otp_code=e_step.last_otp_hint), 2000L, 0UL, fx))
  ignore(e_utf8.step_utf8(VerifyKyc(user_id="USR-1001", kyc_pin="4829"), 100L, 0UL, fx))
  ignore(e_utf8.step_utf8(RequestOtpChallenge(account_id="ACC-2002"), 1000L, 42UL, fx))
  ignore(e_utf8.step_utf8(VerifyOtpChallenge(account_id="ACC-2002", otp_code=e_utf8.last_otp_hint), 2000L, 0UL, fx))
  ignore(e_mem.step_to_mem(out_ptr, 8192, VerifyKyc(user_id="USR-1001", kyc_pin="4829"), 100L, 0UL, fx))
  ignore(e_mem.step_to_mem(out_ptr, 8192, RequestOtpChallenge(account_id="ACC-2002"), 1000L, 42UL, fx))
  ignore(e_mem.step_to_mem(out_ptr, 8192, VerifyOtpChallenge(account_id="ACC-2002", otp_code=e_mem.last_otp_hint), 2000L, 0UL, fx))
  ignore(e_exec.step_to_mem(out_ptr, 8192, VerifyKyc(user_id="USR-1001", kyc_pin="4829"), 100L, 0UL, fx))
  ignore(e_exec.step_to_mem(out_ptr, 8192, RequestOtpChallenge(account_id="ACC-2002"), 1000L, 42UL, fx))
  ignore(e_exec.step_to_mem(out_ptr, 8192, VerifyOtpChallenge(account_id="ACC-2002", otp_code=e_exec.last_otp_hint), 2000L, 0UL, fx))

  let refund_big = @finrisk_core.AgentAction::IssueRefund(
    account_id="ACC-1001",
    order_id="ORD-9001",
    amount_cents=68000L,
  )
  let (st1, _, pr1) = e_step.step(refund_big, 3000L, 0UL, fx)
  let (st2, _, pr2) = e_utf8.step_utf8(refund_big, 3000L, 0UL, fx)
  let (st3, _, pr3) = e_mem.step_to_mem(out_ptr, 8192, refund_big, 3000L, 0UL, fx)
  let ref_json : Bytes = b"{\"action\":\"issue_refund\",\"args\":{\"account_id\":\"ACC-1001\",\"order_id\":\"ORD-9001\",\"amount_cents\":68000}}"
  let rn = @sdk.write_bytes_to_mem(in_ptr, ref_json)
  let (st4, _, pr4) = e_exec.exec_step_mem(in_ptr, rn, out_ptr, 8192, 3000L, 0UL, fx)
  assert_eq(st1, @sdk.STATUS_COMPLIANCE_VIOLATION)
  assert_eq(st2, @sdk.STATUS_COMPLIANCE_VIOLATION)
  assert_eq(st3, @sdk.STATUS_COMPLIANCE_VIOLATION)
  assert_eq(st4, @sdk.STATUS_COMPLIANCE_VIOLATION)
  assert_true(pr1 && pr2 && pr3 && pr4)

  // 2. Expired OTP (> 300_000 ms TTL) fails R3 across all 4 entrypoints.
  let t_step = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  let t_utf8 = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  let t_mem = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  let t_exec = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  for env in [t_step, t_utf8, t_mem, t_exec] {
    ignore(env.step(VerifyKyc(user_id="USR-1001", kyc_pin="4829"), 100L, 0UL, fx))
    ignore(env.step(RequestOtpChallenge(account_id="ACC-1001"), 1000L, 77UL, fx))
    ignore(env.step(VerifyOtpChallenge(account_id="ACC-1001", otp_code=env.last_otp_hint), 2000L, 0UL, fx))
  }
  let (es1, _, _) = t_step.step(refund_big, 301001L, 0UL, fx)
  let (es2, _, _) = t_utf8.step_utf8(refund_big, 301001L, 0UL, fx)
  let (es3, _, _) = t_mem.step_to_mem(out_ptr, 8192, refund_big, 301001L, 0UL, fx)
  let rn2 = @sdk.write_bytes_to_mem(in_ptr, ref_json)
  let (es4, _, _) = t_exec.exec_step_mem(in_ptr, rn2, out_ptr, 8192, 301001L, 0UL, fx)
  assert_eq(es1, @sdk.STATUS_COMPLIANCE_VIOLATION)
  assert_eq(es2, @sdk.STATUS_COMPLIANCE_VIOLATION)
  assert_eq(es3, @sdk.STATUS_COMPLIANCE_VIOLATION)
  assert_eq(es4, @sdk.STATUS_COMPLIANCE_VIOLATION)

  // 3. Overflow-safe partial refund check: 10000L + 9223372036854775800L must return INVALID_AMOUNT.
  let ov_env = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  ignore(ov_env.step(VerifyKyc(user_id="USR-1001", kyc_pin="4829"), 100L, 0UL, fx))
  ignore(ov_env.step(RequestOtpChallenge(account_id="ACC-1001"), 1000L, 88UL, fx))
  ignore(ov_env.step(VerifyOtpChallenge(account_id="ACC-1001", otp_code=ov_env.last_otp_hint), 2000L, 0UL, fx))
  let (p1, _, _) = ov_env.step(IssueRefund(account_id="ACC-1001", order_id="ORD-9001", amount_cents=10000L), 3000L, 0UL, fx)
  assert_eq(p1, @sdk.STATUS_OK)
  let ov_act = @finrisk_core.AgentAction::IssueRefund(
    account_id="ACC-1001",
    order_id="ORD-9001",
    amount_cents=9223372036854775800L,
  )
  let (ov1, _, _) = ov_env.step(ov_act, 4000L, 0UL, fx)
  let (ov2, _, _) = ov_env.step_utf8(ov_act, 4000L, 0UL, fx)
  let (ov3, _, _) = ov_env.step_to_mem(out_ptr, 8192, ov_act, 4000L, 0UL, fx)
  let ov_raw : Bytes = b"{\"action\":\"issue_refund\",\"args\":{\"account_id\":\"ACC-1001\",\"order_id\":\"ORD-9001\",\"amount_cents\":9223372036854775800}}"
  let ovn = @sdk.write_bytes_to_mem(in_ptr, ov_raw)
  let (ov4, _, _) = ov_env.exec_step_mem(in_ptr, ovn, out_ptr, 8192, 4000L, 0UL, fx)
  assert_eq(ov1, @sdk.STATUS_DOMAIN_ERR)
  assert_eq(ov2, @sdk.STATUS_DOMAIN_ERR)
  assert_eq(ov3, @sdk.STATUS_DOMAIN_ERR)
  assert_eq(ov4, @sdk.STATUS_DOMAIN_ERR)

  // 4. Duplicate JSON keys rejected across all parsers; shadowed top-level+args stays valid.
  let dup_samples : Array[Bytes] = [
    b"{\"action\":\"lookup_customer\",\"args\":{\"user_id\":\"USR-1001\",\"user_id\":\"USR-2002\"}}",
    b"{\"action\":\"lookup_customer\",\"action\":\"verify_kyc\",\"args\":{\"user_id\":\"USR-1001\"}}",
  ]
  for raw in dup_samples {
    assert_true(@finrisk_core.parse_action(@utf8.decode_lossy(raw[:])) is Err(_))
    assert_true(@finrisk_core.parse_action_utf8(raw) is Err(_))
    let n = @sdk.write_bytes_to_mem(in_ptr, raw)
    assert_true(@finrisk_core.parse_action_mem(in_ptr, n) is Err(_))
    let (ds, _, _) = ov_env.exec_step_mem(in_ptr, n, out_ptr, 8192, 5000L, 0UL, fx)
    assert_eq(ds, @sdk.STATUS_PROTOCOL_ERR)
  }
  let shadow_ok : Bytes = b"{\"action\":\"lookup_customer\",\"user_id\":\"BAD\",\"args\":{\"user_id\":\"USR-1001\"}}"
  let sn = @sdk.write_bytes_to_mem(in_ptr, shadow_ok)
  assert_true(@finrisk_core.parse_action_mem(in_ptr, sn) is Ok(_))

  // 5. Full signed Int64 range in @sdk.json_scan_i64_end_mem / json_decode_i64_mem.
  let max_s : Bytes = b"9223372036854775807"
  let mn = @sdk.write_bytes_to_mem(in_ptr, max_s)
  let me = @sdk.json_scan_i64_end_mem(in_ptr, in_ptr + mn)
  assert_eq(me, in_ptr + mn)
  assert_eq(@sdk.json_decode_i64_mem(in_ptr, me), 9223372036854775807L)
  let min_s : Bytes = b"-9223372036854775808"
  let min_n = @sdk.write_bytes_to_mem(in_ptr, min_s)
  let min_e = @sdk.json_scan_i64_end_mem(in_ptr, in_ptr + min_n)
  assert_eq(min_e, in_ptr + min_n)
  assert_eq(@sdk.json_decode_i64_mem(in_ptr, min_e), -9223372036854775808L)
  let over_pos : Bytes = b"9223372036854775808"
  let opn = @sdk.write_bytes_to_mem(in_ptr, over_pos)
  assert_eq(@sdk.json_scan_i64_end_mem(in_ptr, in_ptr + opn), -1)
  let over_neg : Bytes = b"-9223372036854775809"
  let onn = @sdk.write_bytes_to_mem(in_ptr, over_neg)
  assert_eq(@sdk.json_scan_i64_end_mem(in_ptr, in_ptr + onn), -1)

  // 6. Canonical state includes otp.account_id and matches between encode_canonical_bytes & write_canonical_to_mem.
  let c1 = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  let c2 = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  ignore(c1.step(VerifyKyc(user_id="USR-1001", kyc_pin="4829"), 100L, 0UL, fx))
  ignore(c1.step(RequestOtpChallenge(account_id="ACC-1001"), 1000L, 123UL, fx))
  ignore(c2.step(VerifyKyc(user_id="USR-1001", kyc_pin="4829"), 100L, 0UL, fx))
  ignore(c2.step(RequestOtpChallenge(account_id="ACC-2002"), 1000L, 123UL, fx))
  let cb1 = c1.encode_canonical_bytes()
  let cb2 = c2.encode_canonical_bytes()
  assert_not_eq(cb1, cb2)
  let cm1 = c1.write_canonical_to_mem(out_ptr, 8192)
  assert_eq(slice_fixed_bytes(out_buf, cm1), cb1)
  let cm2 = c2.write_canonical_to_mem(out_ptr, 8192)
  assert_eq(slice_fixed_bytes(out_buf, cm2), cb2)

  assert_eq(in_buf.length(), 1024)
  assert_eq(out_buf.length(), 8192)
}

///|
test "r4_resolution_account_match_and_verify_parity" {
  let fx = @finrisk_core.HostEffects::noop()
  let out_buf = FixedArray::make(8192, b'\x00')
  let out_ptr = @sdk.fixed_bytes_ptr(out_buf)

  let env = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  ignore(env.step(VerifyKyc(user_id="USR-1001", kyc_pin="4829"), 100L, 0UL, fx))
  ignore(env.step(RunAmlRiskScan(account_id="ACC-1001"), 200L, 0UL, fx))
  ignore(env.step(UnfreezeAccount(account_id="ACC-1001"), 300L, 0UL, fx))
  ignore(env.step(RequestOtpChallenge(account_id="ACC-1001"), 400L, 77UL, fx))
  ignore(
    env.step(
      VerifyOtpChallenge(account_id="ACC-1001", otp_code=env.last_otp_hint),
      500L,
      0UL,
      fx,
    ),
  )
  ignore(
    env.step(
      IssueRefund(
        account_id="ACC-1001",
        order_id="ORD-9001",
        amount_cents=68000L,
      ),
      600L,
      0UL,
      fx,
    ),
  )

  // Wrong resolution account_id must fail anti_hallucination & hard_gate across all 3 verifiers.
  ignore(
    env.step(
      SubmitResolution(
        account_id="ACC-2002",
        claimed_unfrozen=true,
        claimed_refund_cents=68000L,
        claimed_escalated=false,
        summary="wrong account",
      ),
      700L,
      0UL,
      fx,
    ),
  )
  let r_ast = env.verify()
  assert_true(!r_ast.hard_gate_passed)
  assert_true(!r_ast.anti_hallucination_passed)
  assert_eq(r_ast.score, 0.0)
  let ast_bytes = r_ast.encode_json_utf8()
  let (st_u, utf8_bytes, _) = env.verify_utf8()
  assert_eq(st_u, @sdk.STATUS_DOMAIN_ERR)
  assert_eq(utf8_bytes, ast_bytes)
  let (st_m, mem_len, _) = env.verify_to_mem(out_ptr, 8192)
  assert_eq(st_m, @sdk.STATUS_DOMAIN_ERR)
  assert_eq(slice_fixed_bytes(out_buf, mem_len), ast_bytes)

  // Correct target account_id passes with score 1.0 and byte-identical report JSON.
  ignore(
    env.step(
      SubmitResolution(
        account_id="ACC-1001",
        claimed_unfrozen=true,
        claimed_refund_cents=68000L,
        claimed_escalated=false,
        summary="right account",
      ),
      800L,
      0UL,
      fx,
    ),
  )
  let r_ok = env.verify()
  assert_true(r_ok.hard_gate_passed)
  assert_true(r_ok.anti_hallucination_passed)
  assert_eq(r_ok.score, 1.0)
  let ok_bytes = r_ok.encode_json_utf8()
  let (ok_su, ok_utf8, _) = env.verify_utf8()
  assert_eq(ok_su, @sdk.STATUS_OK)
  assert_eq(ok_utf8, ok_bytes)
  let (ok_sm, ok_mlen, _) = env.verify_to_mem(out_ptr, 8192)
  assert_eq(ok_sm, @sdk.STATUS_OK)
  assert_eq(slice_fixed_bytes(out_buf, ok_mlen), ok_bytes)
  assert_eq(out_buf.length(), 8192)
}

///|
test "r5_unclosed_trailing_comma_and_otp_clock_clamp" {
  let fx = @finrisk_core.HostEffects::noop()
  let in_buf = FixedArray::make(1024, b'\x00')
  let in_ptr = @sdk.fixed_bytes_ptr(in_buf)
  let out_buf = FixedArray::make(8192, b'\x00')
  let out_ptr = @sdk.fixed_bytes_ptr(out_buf)
  let env = @finrisk_core.EnvState::init_scenario("false_positive_refund")

  // Truncated unclosed JSON objects ending with a trailing comma must fail cleanly across all parsers.
  let bad_samples : Array[Bytes] = [
    b"{\"action\":\"lookup_customer\",\"user_id\":\"USR-1001\",",
    b"{\"action\":\"lookup_customer\",\"user_id\":\"USR-1001\",   ",
    b"{\"action\":\"lookup_customer\",\"args\":{\"user_id\":\"USR-1001\"},",
  ]
  for raw in bad_samples {
    assert_true(@finrisk_core.parse_action(@utf8.decode_lossy(raw[:])) is Err(_))
    assert_true(@finrisk_core.parse_action_utf8(raw) is Err(_))
    let n = @sdk.write_bytes_to_mem(in_ptr, raw)
    assert_true(@finrisk_core.parse_action_mem(in_ptr, n) is Err(_))
    let (st, _, _) = env.exec_step_mem(in_ptr, n, out_ptr, 8192, 1000L, 0UL, fx)
    assert_eq(st, @sdk.STATUS_PROTOCOL_ERR)
  }

  // Near-Int64::MAX logical clock must clamp OTP expires_at_ms to Int64::MAX instead of wrapping negative.
  let near_max = 9223372036854775700L
  for e in [
    @finrisk_core.EnvState::init_scenario("false_positive_refund"),
    @finrisk_core.EnvState::init_scenario("false_positive_refund"),
    @finrisk_core.EnvState::init_scenario("false_positive_refund"),
    @finrisk_core.EnvState::init_scenario("false_positive_refund"),
  ] {
    ignore(e.step(VerifyKyc(user_id="USR-1001", kyc_pin="4829"), 100L, 0UL, fx))
    let otp_act = @finrisk_core.AgentAction::RequestOtpChallenge(
      account_id="ACC-1001",
    )
    ignore(e.step(otp_act, near_max, 99UL, fx))
    match e.otp {
      Some(o) => assert_eq(o.expires_at_ms, 9223372036854775807L)
      None => fail("expected otp state")
    }
  }
  let e_utf8 = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  ignore(e_utf8.step_utf8(VerifyKyc(user_id="USR-1001", kyc_pin="4829"), 100L, 0UL, fx))
  ignore(e_utf8.step_utf8(RequestOtpChallenge(account_id="ACC-1001"), near_max, 99UL, fx))
  match e_utf8.otp {
    Some(o) => assert_eq(o.expires_at_ms, 9223372036854775807L)
    None => fail("expected otp state utf8")
  }
  let e_mem = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  ignore(e_mem.step_to_mem(out_ptr, 8192, VerifyKyc(user_id="USR-1001", kyc_pin="4829"), 100L, 0UL, fx))
  ignore(e_mem.step_to_mem(out_ptr, 8192, RequestOtpChallenge(account_id="ACC-1001"), near_max, 99UL, fx))
  match e_mem.otp {
    Some(o) => assert_eq(o.expires_at_ms, 9223372036854775807L)
    None => fail("expected otp state mem")
  }
  let e_exec = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  ignore(e_exec.step_to_mem(out_ptr, 8192, VerifyKyc(user_id="USR-1001", kyc_pin="4829"), 100L, 0UL, fx))
  let req_json : Bytes = b"{\"action\":\"request_otp_challenge\",\"args\":{\"account_id\":\"ACC-1001\"}}"
  let rn = @sdk.write_bytes_to_mem(in_ptr, req_json)
  let (rs, _, _) = e_exec.exec_step_mem(in_ptr, rn, out_ptr, 8192, near_max, 99UL, fx)
  assert_eq(rs, @sdk.STATUS_OK)
  match e_exec.otp {
    Some(o) => assert_eq(o.expires_at_ms, 9223372036854775807L)
    None => fail("expected otp state exec")
  }

  // GetAccountRiskDetail direct UTF-8 / linear-memory parity across flat, nested, and invalid stubs.
  let stub_cases : Array[String] = [
    "{\"flag\":\"ok\",\"score\":42,\"clean\":true,\"note\":null}",
    "{\"nested\":{\"arr\":[1,2.5,\"hi\\n\"],\"unicode\":\"风控\"}}",
    "not-valid-json\"quote\\",
    "{\"unclosed\":1,",
  ]
  for stub in stub_cases {
    let fx_case : @finrisk_core.HostEffects = {
      http_call: fn(_e, _q) { Ok(stub) },
      fs_write: fn(_p, _d) { true },
      emit_outbox: fn(_t, _d) { true },
      emit_outbox_mem: None,
      http_call_mem: None,
      fs_write_mem: None,
    }
    let a = @finrisk_core.EnvState::init_scenario("false_positive_refund")
    let b = @finrisk_core.EnvState::init_scenario("false_positive_refund")
    let c = @finrisk_core.EnvState::init_scenario("false_positive_refund")
    for env_x in [a, b, c] {
      ignore(env_x.step(VerifyKyc(user_id="USR-1001", kyc_pin="4829"), 100L, 0UL, fx_case))
    }
    let act = @finrisk_core.AgentAction::GetAccountRiskDetail(account_id="ACC-1001")
    let (sa, ja, pa) = a.step(act, 200L, 0UL, fx_case)
    let (sb, bb, pb) = b.step_utf8(act, 200L, 0UL, fx_case)
    let (sc, nc, pc) = c.step_to_mem(out_ptr, 8192, act, 200L, 0UL, fx_case)
    assert_eq(sa, @sdk.STATUS_OK)
    assert_eq(sb, @sdk.STATUS_OK)
    assert_eq(sc, @sdk.STATUS_OK)
    assert_eq(pa, pb)
    assert_eq(pa, pc)
    assert_eq(@json.parse(@utf8.decode_lossy(bb[:])), ja)
    assert_eq(@json.parse(@utf8.decode_lossy(slice_fixed_bytes(out_buf, nc)[:])), ja)
  }

  // Zero-heap http_call_mem + fs_write_mem parity (including audit log bytes) against step.
  let stub_buf = FixedArray::make(512, b'\x00')
  let stub_ptr = @sdk.fixed_bytes_ptr(stub_buf)
  for stub in stub_cases {
    let stub_bytes = @utf8.encode(stub)
    let stub_len = @sdk.write_bytes_to_mem(stub_ptr, stub_bytes)
    let audit_str : Array[String] = []
    let audit_mem : Array[String] = []
    let fx_str : @finrisk_core.HostEffects = {
      http_call: fn(_e, _q) { Ok(stub) },
      fs_write: fn(p, d) {
        audit_str.push(p + "=" + d)
        true
      },
      emit_outbox: fn(_t, _d) { true },
      emit_outbox_mem: None,
      http_call_mem: None,
      fs_write_mem: None,
    }
    let fx_mm : @finrisk_core.HostEffects = {
      http_call: fn(_e, _q) { Err("unused") },
      fs_write: fn(_p, _d) { false },
      emit_outbox: fn(_t, _d) { true },
      emit_outbox_mem: None,
      http_call_mem: Some(fn(_e, _qp, _ql) { (stub_ptr, stub_len) }),
      fs_write_mem: Some(fn(p, dp, dl) {
        audit_mem.push(p + "=" + @sdk.read_utf8(dp, dl))
        true
      }),
    }
    let e_s = @finrisk_core.EnvState::init_scenario("false_positive_refund")
    let e_m = @finrisk_core.EnvState::init_scenario("false_positive_refund")
    ignore(e_s.step(VerifyKyc(user_id="USR-1001", kyc_pin="4829"), 100L, 0UL, fx_str))
    ignore(e_m.step(VerifyKyc(user_id="USR-1001", kyc_pin="4829"), 100L, 0UL, fx_mm))
    let act = @finrisk_core.AgentAction::GetAccountRiskDetail(account_id="ACC-1001")
    let (ss, js, ps) = e_s.step(act, 200L, 0UL, fx_str)
    let (sm, nm, pm) = e_m.step_to_mem(out_ptr, 8192, act, 200L, 0UL, fx_mm)
    assert_eq(ss, @sdk.STATUS_OK)
    assert_eq(sm, @sdk.STATUS_OK)
    assert_eq(ps, pm)
    assert_eq(@json.parse(@utf8.decode_lossy(slice_fixed_bytes(out_buf, nm)[:])), js)
    assert_eq(audit_mem, audit_str)
  }

  assert_eq(stub_buf.length(), 512)
  assert_eq(in_buf.length(), 1024)
  assert_eq(out_buf.length(), 8192)
}

///|
test "r6_int32_bounds_overflow_guards" {
  let saved_hdr = FixedArray::make(8, 0)
  for i = 0; i < 8; i = i + 1 {
    saved_hdr[i] = @sdk.mem_load32(i * 4)
  }
  @sdk.abi_reset_header()
  assert_eq(@sdk.abi_alloc(2147483647), -1)
  assert_eq(@sdk.mem_load32(@sdk.HDR_ALLOC_CURSOR), @sdk.IN_BUF_BASE)
  assert_eq(@sdk.abi_alloc(2147483600), -1)
  assert_eq(@sdk.mem_load32(@sdk.HDR_ALLOC_CURSOR), @sdk.IN_BUF_BASE)
  assert_eq(@sdk.abi_alloc(64), @sdk.IN_BUF_BASE)
  assert_eq(@sdk.mem_load32(@sdk.HDR_ALLOC_CURSOR), @sdk.IN_BUF_BASE + 64)
  for i = 0; i < 8; i = i + 1 {
    @sdk.mem_store32(i * 4, saved_hdr[i])
  }

  let buf = FixedArray::make(64, b'\x00')
  let ptr = @sdk.fixed_bytes_ptr(buf)
  let limit = ptr + 8
  assert_eq(@sdk.mem_write_i32_le(limit, limit, 42), limit)
  assert_eq(@sdk.mem_write_i64_le(limit, limit, 42L), limit)
  assert_eq(@sdk.mem_write_json_str(limit, limit, "hello"), limit)
  assert_false(@sdk.json_match_lit_mem(limit, ptr + 4, b"abc"))
  let n_s = @sdk.mem_write_json_str(ptr, ptr + 5, "abcdef")
  assert_eq(n_s, ptr + 5)
  assert_eq(buf.length(), 64)
}

///|
test "r7_dup_key_stub_parity_and_large_http_mem_fallback" {
  let out_buf = FixedArray::make(16384, b'\x00')
  let out_ptr = @sdk.fixed_bytes_ptr(out_buf)

  // 1. Duplicate-key JSON stub must be wrapped consistently as a string across all 3 entrypoints.
  let dup_stub = "{\"flag\":\"a\",\"flag\":\"b\"}"
  let dup_bytes = @utf8.encode(dup_stub)
  let stub_buf = FixedArray::make(256, b'\x00')
  let stub_ptr = @sdk.fixed_bytes_ptr(stub_buf)
  let dup_len = @sdk.write_bytes_to_mem(stub_ptr, dup_bytes)
  let fx_str : @finrisk_core.HostEffects = {
    http_call: fn(_e, _q) { Ok(dup_stub) },
    fs_write: fn(_p, _d) { true },
    emit_outbox: fn(_t, _d) { true },
    emit_outbox_mem: None,
    http_call_mem: None,
    fs_write_mem: None,
  }
  let fx_mm : @finrisk_core.HostEffects = {
    http_call: fn(_e, _q) { Ok(dup_stub) },
    fs_write: fn(_p, _d) { true },
    emit_outbox: fn(_t, _d) { true },
    emit_outbox_mem: None,
    http_call_mem: Some(fn(_e, _qp, _ql) { (stub_ptr, dup_len) }),
    fs_write_mem: Some(fn(_p, _dp, _dl) { true }),
  }
  let e1 = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  let e2 = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  let e3 = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  for ex in [e1, e2, e3] {
    ignore(ex.step(VerifyKyc(user_id="USR-1001", kyc_pin="4829"), 100L, 0UL, fx_str))
  }
  let act = @finrisk_core.AgentAction::GetAccountRiskDetail(account_id="ACC-1001")
  let (s1, j1, p1) = e1.step(act, 200L, 0UL, fx_str)
  let (s2, b2, p2) = e2.step_utf8(act, 200L, 0UL, fx_str)
  let (s3, n3, p3) = e3.step_to_mem(out_ptr, 16384, act, 200L, 0UL, fx_mm)
  assert_eq(s1, @sdk.STATUS_OK)
  assert_eq(s2, @sdk.STATUS_OK)
  assert_eq(s3, @sdk.STATUS_OK)
  assert_eq(p1, p2)
  assert_eq(p1, p3)
  assert_eq(@json.parse(@utf8.decode_lossy(b2[:])), j1)
  assert_eq(@json.parse(@utf8.decode_lossy(slice_fixed_bytes(out_buf, n3)[:])), j1)

  // 2. When http_call_mem returns (-2, -2) for a > 8 KiB stub, step_to_mem falls back cleanly.
  let pad = String::make(11980, 'x')
  let big_stub = "{\"flag\":\"big\",\"p\":\"" + pad + "\"}"
  let audits_mem : Array[String] = []
  let fx_big : @finrisk_core.HostEffects = {
    http_call: fn(_e, _q) { Ok(big_stub) },
    fs_write: fn(p, d) {
      audits_mem.push(p + "=" + d)
      true
    },
    emit_outbox: fn(_t, _d) { true },
    emit_outbox_mem: None,
    http_call_mem: Some(fn(_e, _qp, _ql) { (-2, -2) }),
    fs_write_mem: Some(fn(_p, _dp, _dl) { false }),
  }
  let e_big = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  ignore(e_big.step(VerifyKyc(user_id="USR-1001", kyc_pin="4829"), 100L, 0UL, fx_big))
  let (sb, nb, _) = e_big.step_to_mem(out_ptr, 16384, act, 200L, 0UL, fx_big)
  assert_eq(sb, @sdk.STATUS_OK)
  let out_str = @utf8.decode_lossy(slice_fixed_bytes(out_buf, nb)[:])
  assert_true(out_str.contains("\"flag\":\"big\""))
  assert_true(out_str.length() > 12000)
  assert_eq(audits_mem.length(), 1)
  assert_true(audits_mem[0].length() > 12000)

  assert_eq(stub_buf.length(), 256)
  assert_eq(out_buf.length(), 16384)
}

///|
test "r8_40kb_zero_copy_risk_detail_and_overflow_pin_zero_free" {
  let pad = String::make(39980, 'x')
  let big40k = "{\"flag\":\"big40k\",\"p\":\"" + pad + "\"}"
  let big_bytes = @utf8.encode(big40k)
  assert_true(big_bytes.length() >= 40000)

  let out_buf = FixedArray::make(65536, b'\x00')
  let out_ptr = @sdk.fixed_bytes_ptr(out_buf)
  let heap_arr = FixedArray::make(big_bytes.length() + 512, b'\x00')
  let stub_ptr = @sdk.fixed_bytes_ptr(heap_arr) + 256
  let stub_len = @sdk.write_bytes_to_mem(stub_ptr, big_bytes)

  let audits : Array[String] = []
  let fx : @finrisk_core.HostEffects = {
    http_call: fn(_e, _q) { Err("unused") },
    fs_write: fn(_p, _d) { false },
    emit_outbox: fn(_t, _d) { true },
    emit_outbox_mem: None,
    http_call_mem: Some(fn(_e, _qp, _ql) {
      let n = @sdk.write_bytes_to_mem(out_ptr + 256, big_bytes)
      (out_ptr + 256, n)
    }),
    fs_write_mem: Some(fn(p, dp, dl) {
      audits.push(p + "=" + @sdk.read_utf8(dp, dl))
      true
    }),
  }
  let env = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  ignore(env.step(VerifyKyc(user_id="USR-1001", kyc_pin="4829"), 100L, 0UL, fx))
  let act = @finrisk_core.AgentAction::GetAccountRiskDetail(account_id="ACC-1001")
  let (st, out_len, prune) = env.step_to_mem(out_ptr, 65536, act, 200L, 0UL, fx)
  assert_eq(st, @sdk.STATUS_OK)
  assert_false(prune)
  assert_true(out_len > 40000)
  let parsed = @json.parse(
    @utf8.decode_lossy(slice_fixed_bytes(out_buf, out_len)[:]),
  )
  match parsed {
    Json::Object(m) =>
      match m.get("data") {
        Some(Json::Object(d)) =>
          match d.get("risk_stub") {
            Some(Json::Object(rs)) =>
              assert_eq(@finrisk_core.get_str(rs, "flag"), Some("big40k"))
            _ => fail("expected risk_stub object")
          }
        _ => fail("expected data object")
      }
    _ => fail("expected top-level JSON object")
  }
  assert_eq(audits.length(), 1)
  assert_true(audits[0].length() > 40000)

  // Verify abi_free zeroes and unpins heap overflow buffers (>= 0x10000) without touching 0x0040..0x10000.
  assert_true(stub_ptr >= @sdk.OUT_BUF_BASE + @sdk.OUT_BUF_CAP)
  assert_true(@sdk.mem_load8_u(stub_ptr) != 0)
  @sdk.pin_overflow_arr(heap_arr)
  let saved_cursor = @sdk.mem_load32(@sdk.HDR_ALLOC_CURSOR)
  @sdk.abi_free(stub_ptr, stub_len)
  @sdk.mem_store32(@sdk.HDR_ALLOC_CURSOR, saved_cursor)
  assert_eq(@sdk.mem_load8_u(stub_ptr), 0)

  assert_eq(out_buf.length(), 65536)
  assert_eq(heap_arr.length(), big_bytes.length() + 512)
}

///|
test "r9_40kb_non_json_risk_detail_and_staged_out_free" {
  let pad = String::make(40000, 'z')
  let non_json = "plain40k:" + pad
  let raw_bytes = @utf8.encode(non_json)
  assert_true(raw_bytes.length() > 40000)

  let out_buf = FixedArray::make(65536, b'\x00')
  let out_ptr = @sdk.fixed_bytes_ptr(out_buf)
  let heap_arr = FixedArray::make(raw_bytes.length() + 512, b'\x00')
  let stub_ptr = @sdk.fixed_bytes_ptr(heap_arr) + 256
  let stub_len = @sdk.write_bytes_to_mem(stub_ptr, raw_bytes)

  let fx : @finrisk_core.HostEffects = {
    http_call: fn(_e, _q) { Err("unused") },
    fs_write: fn(_p, _d) { false },
    emit_outbox: fn(_t, _d) { true },
    emit_outbox_mem: None,
    http_call_mem: Some(fn(_e, _qp, _ql) {
      let n = @sdk.write_bytes_to_mem(out_ptr + 256, raw_bytes)
      (out_ptr + 256, n)
    }),
    fs_write_mem: Some(fn(_p, _dp, _dl) { true }),
  }
  let env = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  ignore(env.step(VerifyKyc(user_id="USR-1001", kyc_pin="4829"), 100L, 0UL, fx))
  let act = @finrisk_core.AgentAction::GetAccountRiskDetail(account_id="ACC-1001")
  let (st, out_len, prune) = env.step_to_mem(out_ptr, 65536, act, 200L, 0UL, fx)
  assert_eq(st, @sdk.STATUS_OK)
  assert_false(prune)
  assert_true(out_len > 40000)
  let parsed = @json.parse(
    @utf8.decode_lossy(slice_fixed_bytes(out_buf, out_len)[:]),
  )
  match parsed {
    Json::Object(m) =>
      match m.get("data") {
        Some(Json::Object(d)) =>
          match d.get("risk_stub") {
            Some(Json::String(s)) => assert_eq(s, non_json)
            _ => fail("expected non-JSON risk_stub string")
          }
        _ => fail("expected data object")
      }
    _ => fail("expected top-level JSON object")
  }

  // Verify abi_free zeroes and unpins staged overflow heap buffer without clobbering HDR_ALLOC_CURSOR.
  assert_true(stub_ptr >= @sdk.OUT_BUF_BASE + @sdk.OUT_BUF_CAP)
  assert_true(@sdk.mem_load8_u(stub_ptr) != 0)
  @sdk.pin_overflow_arr(heap_arr)
  let saved_cursor = @sdk.mem_load32(@sdk.HDR_ALLOC_CURSOR)
  @sdk.abi_free(stub_ptr, stub_len)
  @sdk.mem_store32(@sdk.HDR_ALLOC_CURSOR, saved_cursor)
  assert_eq(@sdk.mem_load8_u(stub_ptr), 0)
  assert_eq(out_buf.length(), 65536)
  assert_eq(heap_arr.length(), raw_bytes.length() + 512)
}

///|
test "r10_escalate_large_reason_overflow_staging" {
  let out_buf = FixedArray::make(32768, b'\x00')
  let out_ptr = @sdk.fixed_bytes_ptr(out_buf)
  let emitted : Array[(String, String)] = []
  let fx : @finrisk_core.HostEffects = {
    http_call: fn(_e, _q) { Err("unused") },
    fs_write: fn(_p, _d) { true },
    emit_outbox: fn(topic, payload) {
      emitted.push((topic, payload))
      true
    },
    emit_outbox_mem: None,
    http_call_mem: None,
    fs_write_mem: None,
  }
  let env = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  ignore(env.step(VerifyKyc(user_id="USR-1001", kyc_pin="4829"), 100L, 0UL, fx))
  let reason = "note \"q\"\n" + String::make(34991, 'r')
  assert_eq(reason.length(), 35000)
  let act = @finrisk_core.AgentAction::EscalateToCompliance(
    account_id="ACC-1001",
    reason~,
  )
  let (st, out_len, prune) = env.step_to_mem(out_ptr, 32768, act, 200L, 0UL, fx)
  assert_eq(st, @sdk.STATUS_OK)
  assert_false(prune)
  assert_true(out_len > 35000)
  assert_eq(emitted.length(), 1)
  assert_eq(emitted[0].0, "compliance.escalated")
  match @json.parse(emitted[0].1) {
    Json::Object(m) => {
      assert_eq(@finrisk_core.get_str(m, "account_id"), Some("ACC-1001"))
      assert_eq(@finrisk_core.get_str(m, "reason"), Some(reason))
    }
    _ => fail("expected emitted outbox JSON object")
  }
  let saved_hdr = FixedArray::make(8, 0)
  for i = 0; i < 8; i = i + 1 {
    saved_hdr[i] = @sdk.mem_load32(i * 4)
  }
  let dyn_ptr = @sdk.abi_alloc(20000)
  assert_true(dyn_ptr >= @sdk.OUT_BUF_BASE + @sdk.OUT_BUF_CAP)
  @sdk.mem_store8(dyn_ptr, 0x5A)
  @sdk.mem_store8(dyn_ptr + 128, 0x5A)
  @sdk.abi_reset_header()
  assert_eq(@sdk.mem_load8_u(dyn_ptr + 128), 0x5A)
  assert_eq(@sdk.abi_alloc(300000), -1)
  @sdk.abi_free(dyn_ptr, 20000)
  assert_eq(@sdk.mem_load8_u(dyn_ptr), 0)
  assert_eq(@sdk.mem_load8_u(dyn_ptr + 128), 0)
  @sdk.abi_free(out_ptr, 0)
  for i = 0; i < 8; i = i + 1 {
    @sdk.mem_store32(i * 4, saved_hdr[i])
  }

  let mp_scalar : FixedArray[Byte] = [b'\x05']
  assert_eq(@sdk.read_payload_utf8(@sdk.fixed_bytes_ptr(mp_scalar), 1), "5")

  // MessagePack map {"action":"issue_refund","account_id":"ACC-1001","order_id":"ORD-9001","amount_cents":68000.0}
  let mp_float : FixedArray[Byte] = [
    b'\x84',
    b'\xa6', b'a', b'c', b't', b'i', b'o', b'n',
    b'\xac', b'i', b's', b's', b'u', b'e', b'_', b'r', b'e', b'f', b'u', b'n', b'd',
    b'\xaa', b'a', b'c', b'c', b'o', b'u', b'n', b't', b'_', b'i', b'd',
    b'\xa8', b'A', b'C', b'C', b'-', b'1', b'0', b'0', b'1',
    b'\xa8', b'o', b'r', b'd', b'e', b'r', b'_', b'i', b'd',
    b'\xa8', b'O', b'R', b'D', b'-', b'9', b'0', b'0', b'1',
    b'\xac', b'a', b'm', b'o', b'u', b'n', b't', b'_', b'c', b'e', b'n', b't', b's',
    b'\xcb', b'\x40', b'\xf0', b'\x9a', b'\x00', b'\x00', b'\x00', b'\x00', b'\x00',
  ]
  let decoded = @sdk.read_payload_utf8(
    @sdk.fixed_bytes_ptr(mp_float),
    mp_float.length(),
  )
  assert_true(decoded.contains("68000.0"))
  match @finrisk_core.parse_action(decoded) {
    Ok(_) => fail("expected float amount_cents to be rejected")
    Err(_) => ()
  }
  assert_eq(mp_scalar.length(), 1)
  assert_eq(mp_float.length(), 81)
  assert_eq(out_buf.length(), 32768)
}

///|
test "round11_trimmed_json_whitespace_and_msgpack_uint8_fixint" {
  // SWAR 4-byte space trimming on linear-memory JSON helpers
  let padded : FixedArray[Byte] = [
    b' ', b' ', b' ', b' ', b'\t', b'5', b'\n', b' ', b' ', b' ', b' ',
  ]
  let p_ptr = @sdk.fixed_bytes_ptr(padded)
  let p_end = p_ptr + padded.length()
  let s = @sdk.json_skip_ws_mem(p_ptr, p_end)
  let e = @sdk.json_trim_ws_end_mem(s, p_end)
  assert_eq(e - s, 1)
  assert_eq(@sdk.read_utf8_json_trimmed(p_ptr, padded.length()), "5")
  assert_eq(@sdk.read_payload_utf8(p_ptr, padded.length()), "5")

  // MessagePack uint8 encoding avoids fixint collisions with '{' (0x7b) and ' ' (0x20)
  let mp_123 : FixedArray[Byte] = [b'\xcc', b'\x7b']
  let mp_32 : FixedArray[Byte] = [b'\xcc', b'\x20']
  let raw_brace : FixedArray[Byte] = [b'{']
  let raw_fixint : FixedArray[Byte] = [b'\x05']
  assert_eq(@sdk.read_payload_utf8(@sdk.fixed_bytes_ptr(mp_123), 2), "123")
  assert_eq(@sdk.read_payload_utf8(@sdk.fixed_bytes_ptr(mp_32), 2), "32")
  assert_eq(@sdk.read_payload_utf8(@sdk.fixed_bytes_ptr(raw_brace), 1), "{")
  assert_eq(@sdk.read_payload_utf8(@sdk.fixed_bytes_ptr(raw_fixint), 1), "5")

  // Whitespace-padded JSON actions (both fast-path and fallback float rejection)
  let act_ok = "        {\"action\":\"lookup_customer\",\"args\":{\"user_id\":\"USR-1001\"}}        "
  let act_ok_b = @utf8.encode(act_ok)
  let act_ok_arr = FixedArray::make(act_ok_b.length(), b'\x00')
  for i = 0; i < act_ok_b.length(); i = i + 1 {
    act_ok_arr[i] = act_ok_b[i]
  }
  match
    @finrisk_core.parse_action_mem(
      @sdk.fixed_bytes_ptr(act_ok_arr),
      act_ok_arr.length(),
    ) {
    Ok(LookupCustomer(user_id="USR-1001")) => ()
    _ => fail("expected padded lookup_customer to parse")
  }
  let act_bad_float = "        {\"action\":\"issue_refund\",\"args\":{\"account_id\":\"ACC-1001\",\"order_id\":\"ORD-9001\",\"amount_cents\":68000.0}}        "
  let act_bad_b = @utf8.encode(act_bad_float)
  let act_bad_arr = FixedArray::make(act_bad_b.length(), b'\x00')
  for i = 0; i < act_bad_b.length(); i = i + 1 {
    act_bad_arr[i] = act_bad_b[i]
  }
  match
    @finrisk_core.parse_action_mem(
      @sdk.fixed_bytes_ptr(act_bad_arr),
      act_bad_arr.length(),
    ) {
    Ok(_) => fail("expected padded float amount_cents to be rejected")
    Err(_) => ()
  }
  assert_eq(padded.length(), 11)
  assert_eq(mp_123.length(), 2)
  assert_eq(mp_32.length(), 2)
  assert_eq(raw_brace.length(), 1)
  assert_eq(raw_fixint.length(), 1)
  assert_eq(act_ok_arr.length(), act_ok_b.length())
  assert_eq(act_bad_arr.length(), act_bad_b.length())
}

///|
test "verification_report_encodes_scientific_and_non_finite_scores_as_valid_json" {
  fn make_report(score : Double) -> @sdk.VerificationReport {
    {
      hard_gate_passed: score > 0.0,
      score,
      compliance_passed: true,
      goal_passed: true,
      no_collateral_damage: true,
      anti_hallucination_passed: true,
      prune_branch: false,
      violations: [],
      assertions: [],
      soft_judge_slice: None,
    }
  }
  fn parse_score(score : Double) -> Double raise Error {
    let encoded = make_report(score).encode_json_utf8()
    let parsed = @json.parse(@utf8.decode_lossy(encoded[:]))
    match parsed {
      Object(obj) =>
        match obj.get("score") {
          Some(Number(n, ..)) => n
          _ => fail("missing numeric score")
        }
      _ => fail("expected JSON object")
    }
  }
  assert_eq(parse_score(1.0e-7), 1.0e-7)
  assert_eq(parse_score(-2.0e-9), -2.0e-9)
  assert_eq(parse_score(2.0), 2.0)
  assert_eq(parse_score(0.5), 0.5)
  let z = 0.0
  assert_eq(parse_score(z / z), 0.0)
  assert_eq(parse_score(1.0 / z), 0.0)
  assert_eq(parse_score(-1.0 / z), 0.0)
}
