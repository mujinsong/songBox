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
