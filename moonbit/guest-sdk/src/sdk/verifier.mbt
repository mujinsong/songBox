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
    expected: i64_to_decimal_string(expected),
    actual: i64_to_decimal_string(actual),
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
    expected: if expected { "true" } else { "false" },
    actual: if actual { "true" } else { "false" },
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

///|
pub fn VerificationReport::encode_json_utf8(
  self : VerificationReport,
  soft_slice_raw_utf8? : Bytes? = None,
) -> Bytes {
  let buf = Buffer(capacity=512)
  write_raw_ascii(buf, b"{\"hard_gate_passed\":")
  write_json_bool_utf8(buf, self.hard_gate_passed)
  write_raw_ascii(buf, b",\"score\":")
  if self.score == 1.0 {
    write_raw_ascii(buf, b"1.0")
  } else if self.score == 0.0 ||
    self.score != self.score ||
    self.score > 1.7976931348623157e308 ||
    self.score < -1.7976931348623157e308 {
    write_raw_ascii(buf, b"0.0")
  } else {
    let s = self.score.to_string()
    buf.write_string_utf8(s[:])
    if !s.contains(".") && !s.contains("e") && !s.contains("E") {
      write_raw_ascii(buf, b".0")
    }
  }
  write_raw_ascii(buf, b",\"compliance_passed\":")
  write_json_bool_utf8(buf, self.compliance_passed)
  write_raw_ascii(buf, b",\"goal_passed\":")
  write_json_bool_utf8(buf, self.goal_passed)
  write_raw_ascii(buf, b",\"no_collateral_damage\":")
  write_json_bool_utf8(buf, self.no_collateral_damage)
  write_raw_ascii(buf, b",\"anti_hallucination_passed\":")
  write_json_bool_utf8(buf, self.anti_hallucination_passed)
  write_raw_ascii(buf, b",\"prune_branch\":")
  write_json_bool_utf8(buf, self.prune_branch)
  write_raw_ascii(buf, b",\"violations\":[")
  for i = 0; i < self.violations.length(); i = i + 1 {
    if i > 0 {
      buf.write_byte(b',')
    }
    let v = self.violations[i]
    write_raw_ascii(buf, b"{\"rule_id\":")
    write_json_str_utf8(buf, v.rule_id)
    write_raw_ascii(buf, b",\"severity\":")
    write_json_str_utf8(buf, v.severity)
    write_raw_ascii(buf, b",\"step_idx\":")
    write_json_i32_utf8(buf, v.step_idx)
    write_raw_ascii(buf, b",\"action\":")
    write_json_str_utf8(buf, v.action)
    write_raw_ascii(buf, b",\"reason\":")
    write_json_str_utf8(buf, v.reason)
    buf.write_byte(b'}')
  }
  write_raw_ascii(buf, b"],\"assertions\":[")
  for i = 0; i < self.assertions.length(); i = i + 1 {
    if i > 0 {
      buf.write_byte(b',')
    }
    let a = self.assertions[i]
    write_raw_ascii(buf, b"{\"name\":")
    write_json_str_utf8(buf, a.name)
    write_raw_ascii(buf, b",\"passed\":")
    write_json_bool_utf8(buf, a.passed)
    write_raw_ascii(buf, b",\"expected\":")
    write_json_str_utf8(buf, a.expected)
    write_raw_ascii(buf, b",\"actual\":")
    write_json_str_utf8(buf, a.actual)
    buf.write_byte(b'}')
  }
  buf.write_byte(b']')
  match self.soft_judge_slice {
    Some(js) => {
      write_raw_ascii(buf, b",\"soft_judge_slice\":")
      match soft_slice_raw_utf8 {
        Some(raw) => write_raw_ascii(buf, raw)
        None => buf.write_string_utf8(js.stringify()[:])
      }
    }
    None => ()
  }
  buf.write_byte(b'}')
  buf.to_bytes()
}
