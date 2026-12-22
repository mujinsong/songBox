///|
/// Co-located Process Compliance Deterministic Finite Automaton (ComplianceDFA).
/// Lives directly inside Guest linear memory so every Snapshot & Fork automatically
/// clones exact compliance state, milestones, and violation history.

///|
#derive(@json.ToJson, @json.FromJson, Eq)
pub(all) struct Violation {
  rule_id : String
  severity : String
  step_idx : Int32
  action : String
  reason : String
}

///|
pub(all) enum GuardDecision {
  Pass
  Violate(rule_id~ : String, reason~ : String)
}

///|
#derive(@json.ToJson, @json.FromJson, Eq)
pub(all) struct ComplianceDFA {
  mut step_idx : Int32
  mut milestones : Array[String]
  mut transitions : Array[String]
  mut violations : Array[Violation]
  mut poisoned : Bool
  short_circuit_on_violation : Bool
}

///|
pub fn ComplianceDFA::new(
  short_circuit_on_violation? : Bool = true,
) -> ComplianceDFA {
  {
    step_idx: 0,
    milestones: [],
    transitions: [],
    violations: [],
    poisoned: false,
    short_circuit_on_violation,
  }
}

///|
pub fn ComplianceDFA::has_milestone(self : ComplianceDFA, name : String) -> Bool {
  for m in self.milestones {
    if m == name {
      return true
    }
  }
  false
}

///|
pub fn ComplianceDFA::mark_milestone(self : ComplianceDFA, name : String) -> Unit {
  if !self.has_milestone(name) {
    self.milestones.push(name)
  }
}

///|
pub fn ComplianceDFA::record_transition(
  self : ComplianceDFA,
  action : String,
) -> Unit {
  self.step_idx = self.step_idx + 1
  self.transitions.push(action)
}

///|
pub fn ComplianceDFA::record_violation(
  self : ComplianceDFA,
  rule_id : String,
  action : String,
  reason : String,
  severity? : String = "critical",
) -> Violation {
  let v : Violation = {
    rule_id,
    severity,
    step_idx: self.step_idx,
    action,
    reason,
  }
  self.violations.push(v)
  if self.short_circuit_on_violation {
    self.poisoned = true
  }
  v
}

///|
pub fn ComplianceDFA::is_clean(self : ComplianceDFA) -> Bool {
  self.violations.is_empty()
}

///|
pub fn ComplianceDFA::should_prune(self : ComplianceDFA) -> Bool {
  self.poisoned && self.short_circuit_on_violation
}

///|
pub fn ComplianceDFA::canonical_json(self : ComplianceDFA) -> Json {
  let ms = self.milestones.copy()
  ms.sort()
  let vs : Array[Json] = []
  for v in self.violations {
    vs.push(@json.ToJson::to_json(v))
  }
  {
    "milestones": Json::array(ms.map(fn(s) { Json::string(s) })),
    "poisoned": Json::boolean(self.poisoned),
    "violations": Json::array(vs),
  }
}

///|
pub fn ComplianceDFA::encode_canonical_into(
  self : ComplianceDFA,
  buf : Buffer,
) -> Unit {
  let ms = self.milestones.copy()
  ms.sort()
  buf.write_int_le(ms.length())
  for m in ms {
    write_str_framed(buf, m)
  }
  buf.write_byte(if self.poisoned { b'\x01' } else { b'\x00' })
  buf.write_int_le(self.violations.length())
  for v in self.violations {
    write_str_framed(buf, v.rule_id)
    write_str_framed(buf, v.severity)
    buf.write_int_le(v.step_idx)
    write_str_framed(buf, v.action)
    write_str_framed(buf, v.reason)
  }
}
