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
