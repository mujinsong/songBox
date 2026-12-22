///|
/// Co-located Two-Layer Stateful Verifier primitives.

///|
#derive(@json.ToJson, @json.FromJson, Eq)
pub(all) struct AssertionResult {
  name : String
  passed : Bool
  expected : String
  actual : String
}

///|
#derive(@json.ToJson, @json.FromJson)
pub(all) struct VerificationReport {
  hard_gate_passed : Bool
  score : Double
  compliance_passed : Bool
  goal_passed : Bool
  no_collateral_damage : Bool
  anti_hallucination_passed : Bool
  prune_branch : Bool
  violations : Array[Violation]
  assertions : Array[AssertionResult]
  soft_judge_slice : Json?
}

///|
pub fn assert_eq_str(
  name : String,
  expected : String,
  actual : String,
) -> AssertionResult {
  { name, passed: expected == actual, expected, actual }
}

///|
pub fn assert_eq_int64(
  name : String,
  expected : Int64,
  actual : Int64,
) -> AssertionResult {
  {
    name,
    passed: expected == actual,
    expected: expected.to_string(),
    actual: actual.to_string(),
  }
}

///|
pub fn assert_eq_bool(
  name : String,
  expected : Bool,
  actual : Bool,
) -> AssertionResult {
  {
    name,
    passed: expected == actual,
    expected: expected.to_string(),
    actual: actual.to_string(),
  }
}

///|
pub fn build_verification_report(
  dfa : ComplianceDFA,
  goal_assertions : Array[AssertionResult],
  collateral_assertions : Array[AssertionResult],
  hallucination_assertions : Array[AssertionResult],
  soft_slice : Json,
) -> VerificationReport {
  let compliance_passed = dfa.is_clean()
  let mut goal_passed = true
  let mut no_collateral_damage = true
  let mut anti_hallucination_passed = true
  let all : Array[AssertionResult] = []
  for a in goal_assertions {
    if !a.passed {
      goal_passed = false
    }
    all.push(a)
  }
  for a in collateral_assertions {
    if !a.passed {
      no_collateral_damage = false
    }
    all.push(a)
  }
  for a in hallucination_assertions {
    if !a.passed {
      anti_hallucination_passed = false
    }
    all.push(a)
  }
  let hard_gate_passed = compliance_passed &&
    goal_passed &&
    no_collateral_damage &&
    anti_hallucination_passed
  let score = if hard_gate_passed { 1.0 } else { 0.0 }
  {
    hard_gate_passed,
    score,
    compliance_passed,
    goal_passed,
    no_collateral_damage,
    anti_hallucination_passed,
    prune_branch: dfa.should_prune(),
    violations: dfa.violations.copy(),
    assertions: all,
    soft_judge_slice: if hard_gate_passed { Some(soft_slice) } else { None },
  }
}
