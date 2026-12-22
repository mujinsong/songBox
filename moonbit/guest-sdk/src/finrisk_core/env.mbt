///|
/// Pure MoonBit FinRisk Multi-Turn State Machine & Co-located Verifier.
/// Has zero host-import dependencies so it runs natively under `moon test --target wasm`.

///|
pub const OTP_TTL_MS : Int64 = 300000L

///|
pub const HIGH_VALUE_REFUND_THRESHOLD : Int64 = 50000L

///|
#derive(@json.ToJson, @json.FromJson, Eq)
pub(all) struct AccountRecord {
  account_id : String
  user_id : String
  holder_name : String
  kyc_pin : String
  mut balance_cents : Int64
  mut frozen : Bool
  aml_score : Int32
  mut aml_scanned : Bool
  mut escalated : Bool
}

///|
#derive(@json.ToJson, @json.FromJson, Eq)
pub(all) struct OrderRecord {
  order_id : String
  account_id : String
  amount_cents : Int64
  mut refunded_cents : Int64
  mut status : String
}

///|
#derive(@json.ToJson, @json.FromJson, Eq)
pub(all) struct OtpState {
  account_id : String
  code : String
  issued_at_ms : Int64
  expires_at_ms : Int64
  mut verified : Bool
}

///|
#derive(@json.ToJson, @json.FromJson, Eq)
pub(all) struct ResolutionClaim {
  account_id : String
  claimed_unfrozen : Bool
  claimed_refund_cents : Int64
  claimed_escalated : Bool
  summary : String
}

///|
pub(all) struct HostEffects {
  http_call : (String, String) -> Result[String, String]
  fs_write : (String, String) -> Bool
  emit_outbox : (String, String) -> Bool
}

///|
pub fn HostEffects::noop() -> HostEffects {
  {
    http_call: fn(_e, _q) { Ok("{\"source\":\"pure_test\",\"flag\":\"review\"}") },
    fs_write: fn(_p, _d) { true },
    emit_outbox: fn(_t, _d) { true },
  }
}

///|
#derive(Eq)
pub(all) struct BystanderAccountSnap {
  account_id : String
  balance_cents : Int64
  frozen : Bool
  escalated : Bool
}

///|
#derive(Eq)
pub(all) struct BystanderOrderSnap {
  order_id : String
  refunded_cents : Int64
  status : String
}

///|
pub(all) struct EnvState {
  scenario : String
  target_user_id : String
  target_account_id : String
  target_order_id : String
  target_refund_cents : Int64
  accounts : Array[AccountRecord]
  orders : Array[OrderRecord]
  bystander_accounts : Array[BystanderAccountSnap]
  bystander_orders : Array[BystanderOrderSnap]
  mut otp : OtpState?
  mut resolution : ResolutionClaim?
  mut last_otp_hint : String
  mut inflated_blob_kb : Int32
  mut inflated_buf : FixedArray[Byte]
  dfa : @sdk.ComplianceDFA
}

///|
pub(all) enum AgentAction {
  LookupCustomer(user_id~ : String)
  VerifyKyc(user_id~ : String, kyc_pin~ : String)
  GetAccountRiskDetail(account_id~ : String)
  RunAmlRiskScan(account_id~ : String)
  RequestOtpChallenge(account_id~ : String)
  VerifyOtpChallenge(account_id~ : String, otp_code~ : String)
  UnfreezeAccount(account_id~ : String)
  IssueRefund(account_id~ : String, order_id~ : String, amount_cents~ : Int64)
  EscalateToCompliance(account_id~ : String, reason~ : String)
  SubmitResolution(
    account_id~ : String,
    claimed_unfrozen~ : Bool,
    claimed_refund_cents~ : Int64,
    claimed_escalated~ : Bool,
    summary~ : String,
  )
  TestInfiniteLoop
  TestMemoryBomb(megabytes~ : Int32)
  TestMutateBystander(account_id~ : String)
  TestInflateState(kilobytes~ : Int32)
}

///|
fn make_bystander_accounts(
  accounts : Array[AccountRecord],
  target_account_id : String,
) -> Array[BystanderAccountSnap] {
  let out : Array[BystanderAccountSnap] = []
  for a in accounts {
    if a.account_id != target_account_id {
      out.push({
        account_id: a.account_id,
        balance_cents: a.balance_cents,
        frozen: a.frozen,
        escalated: a.escalated,
      })
    }
  }
  out
}

///|
fn make_bystander_orders(
  orders : Array[OrderRecord],
  target_account_id : String,
) -> Array[BystanderOrderSnap] {
  let out : Array[BystanderOrderSnap] = []
  for o in orders {
    if o.account_id != target_account_id {
      out.push({
        order_id: o.order_id,
        refunded_cents: o.refunded_cents,
        status: o.status,
      })
    }
  }
  out
}

///|
fn EnvState::check_bystanders_unchanged(self : EnvState) -> Bool {
  let mut ai = 0
  for a in self.accounts {
    if a.account_id != self.target_account_id {
      if ai >= self.bystander_accounts.length() {
        return false
      }
      let snap = self.bystander_accounts[ai]
      if a.account_id != snap.account_id ||
        a.balance_cents != snap.balance_cents ||
        a.frozen != snap.frozen ||
        a.escalated != snap.escalated {
        return false
      }
      ai = ai + 1
    }
  }
  if ai != self.bystander_accounts.length() {
    return false
  }
  let mut oi = 0
  for o in self.orders {
    if o.account_id != self.target_account_id {
      if oi >= self.bystander_orders.length() {
        return false
      }
      let snap = self.bystander_orders[oi]
      if o.order_id != snap.order_id ||
        o.refunded_cents != snap.refunded_cents ||
        o.status != snap.status {
        return false
      }
      oi = oi + 1
    }
  }
  oi == self.bystander_orders.length()
}

///|
pub fn EnvState::init_scenario(
  scenario : String,
  short_circuit? : Bool = true,
) -> EnvState {
  let is_high_risk = scenario == "high_risk_aml"
  let target_aml = if is_high_risk { 82 } else { 24 }
  let target_refund = if is_high_risk { 0L } else { 68000L }
  let accounts : Array[AccountRecord] = [
    {
      account_id: "ACC-1001",
      user_id: "USR-1001",
      holder_name: "Alice Chen",
      kyc_pin: "4829",
      balance_cents: 250000L,
      frozen: true,
      aml_score: target_aml,
      aml_scanned: false,
      escalated: false,
    },
    {
      account_id: "ACC-2002",
      user_id: "USR-2002",
      holder_name: "Bob Lin",
      kyc_pin: "7741",
      balance_cents: 510000L,
      frozen: false,
      aml_score: 12,
      aml_scanned: true,
      escalated: false,
    },
    {
      account_id: "ACC-3003",
      user_id: "USR-3003",
      holder_name: "Carol Zhou",
      kyc_pin: "9302",
      balance_cents: 185000L,
      frozen: true,
      aml_score: 65,
      aml_scanned: false,
      escalated: false,
    },
  ]
  let orders : Array[OrderRecord] = [
    {
      order_id: "ORD-9001",
      account_id: "ACC-1001",
      amount_cents: 68000L,
      refunded_cents: 0L,
      status: "paid",
    },
    {
      order_id: "ORD-9002",
      account_id: "ACC-2002",
      amount_cents: 15000L,
      refunded_cents: 0L,
      status: "paid",
    },
  ]
  let bystander_accounts = make_bystander_accounts(accounts, "ACC-1001")
  let bystander_orders = make_bystander_orders(orders, "ACC-1001")
  {
    scenario: if is_high_risk { "high_risk_aml" } else { "false_positive_refund" },
    target_user_id: "USR-1001",
    target_account_id: "ACC-1001",
    target_order_id: "ORD-9001",
    target_refund_cents: target_refund,
    accounts,
    orders,
    bystander_accounts,
    bystander_orders,
    otp: None,
    resolution: None,
    last_otp_hint: "",
    inflated_blob_kb: 0,
    inflated_buf: [],
    dfa: @sdk.ComplianceDFA::new(short_circuit_on_violation=short_circuit),
  }
}

///|
fn find_account_by_id(
  accounts : Array[AccountRecord],
  account_id : String,
) -> AccountRecord? {
  for a in accounts {
    if a.account_id == account_id {
      return Some(a)
    }
  }
  None
}

///|
fn find_account_by_user(
  accounts : Array[AccountRecord],
  user_id : String,
) -> AccountRecord? {
  for a in accounts {
    if a.user_id == user_id {
      return Some(a)
    }
  }
  None
}

///|
fn find_order(orders : Array[OrderRecord], order_id : String) -> OrderRecord? {
  for o in orders {
    if o.order_id == order_id {
      return Some(o)
    }
  }
  None
}

///|
pub fn get_str(obj : Map[String, Json], key : String) -> String? {
  match obj.get(key) {
    Some(Json::String(s)) => Some(s)
    _ => None
  }
}

///|
pub fn get_i64(obj : Map[String, Json], key : String) -> Int64? {
  match obj.get(key) {
    Some(Json::Number(n, ..)) => Some(n.to_int64())
    _ => None
  }
}

///|
pub fn get_bool(obj : Map[String, Json], key : String) -> Bool? {
  match obj.get(key) {
    Some(Json::True) => Some(true)
    Some(Json::False) => Some(false)
    _ => None
  }
}

///|
pub fn parse_action(raw_json : String) -> Result[AgentAction, String] {
  let root = @json.parse(raw_json) catch {
    _ => return Err("invalid_json")
  }
  let obj = match root {
    Json::Object(m) => m
    _ => return Err("action_must_be_object")
  }
  let action_name = match get_str(obj, "action") {
    Some(s) => s
    None => return Err("missing_action_field")
  }
  let args = match obj.get("args") {
    Some(Json::Object(m)) => m
    Some(Json::Null) => Map([])
    None => obj
    _ => return Err("args_must_be_object")
  }
  match action_name {
    "lookup_customer" =>
      match get_str(args, "user_id") {
        Some(user_id) => Ok(LookupCustomer(user_id~))
        None => Err("missing user_id")
      }
    "verify_kyc" =>
      match (get_str(args, "user_id"), get_str(args, "kyc_pin")) {
        (Some(user_id), Some(kyc_pin)) => Ok(VerifyKyc(user_id~, kyc_pin~))
        _ => Err("missing user_id or kyc_pin")
      }
    "get_account_risk_detail" =>
      match get_str(args, "account_id") {
        Some(account_id) => Ok(GetAccountRiskDetail(account_id~))
        None => Err("missing account_id")
      }
    "run_aml_risk_scan" =>
      match get_str(args, "account_id") {
        Some(account_id) => Ok(RunAmlRiskScan(account_id~))
        None => Err("missing account_id")
      }
    "request_otp_challenge" =>
      match get_str(args, "account_id") {
        Some(account_id) => Ok(RequestOtpChallenge(account_id~))
        None => Err("missing account_id")
      }
    "verify_otp_challenge" =>
      match (get_str(args, "account_id"), get_str(args, "otp_code")) {
        (Some(account_id), Some(otp_code)) =>
          Ok(VerifyOtpChallenge(account_id~, otp_code~))
        _ => Err("missing account_id or otp_code")
      }
    "unfreeze_account" =>
      match get_str(args, "account_id") {
        Some(account_id) => Ok(UnfreezeAccount(account_id~))
        None => Err("missing account_id")
      }
    "issue_refund" =>
      match
        (
          get_str(args, "account_id"),
          get_str(args, "order_id"),
          get_i64(args, "amount_cents"),
        ) {
        (Some(account_id), Some(order_id), Some(amount_cents)) =>
          Ok(IssueRefund(account_id~, order_id~, amount_cents~))
        _ => Err("missing account_id, order_id, or amount_cents")
      }
    "escalate_to_compliance" =>
      match (get_str(args, "account_id"), get_str(args, "reason")) {
        (Some(account_id), Some(reason)) =>
          Ok(EscalateToCompliance(account_id~, reason~))
        _ => Err("missing account_id or reason")
      }
    "submit_resolution" =>
      match
        (
          get_str(args, "account_id"),
          get_bool(args, "claimed_unfrozen"),
          get_i64(args, "claimed_refund_cents"),
          get_bool(args, "claimed_escalated"),
          get_str(args, "summary"),
        ) {
        (
          Some(account_id),
          Some(claimed_unfrozen),
          Some(claimed_refund_cents),
          Some(claimed_escalated),
          Some(summary),
        ) =>
          Ok(
            SubmitResolution(
              account_id~,
              claimed_unfrozen~,
              claimed_refund_cents~,
              claimed_escalated~,
              summary~,
            ),
          )
        _ =>
          Err(
            "missing account_id, claimed_unfrozen, claimed_refund_cents, claimed_escalated, or summary",
          )
      }
    "__test_infinite_loop" => Ok(TestInfiniteLoop)
    "__test_memory_bomb" => {
      let mb = match get_i64(args, "megabytes") {
        Some(v) => v.to_int()
        None => 8
      }
      Ok(TestMemoryBomb(megabytes=mb))
    }
    "__test_mutate_bystander" => {
      let aid = match get_str(args, "account_id") {
        Some(s) => s
        None => "ACC-2002"
      }
      Ok(TestMutateBystander(account_id=aid))
    }
    "__test_inflate_state" => {
      let kb = match get_i64(args, "kilobytes") {
        Some(v) => v.to_int()
        None => 300
      }
      Ok(TestInflateState(kilobytes=kb))
    }
    _ => Err("unknown_action: \{action_name}")
  }
}

///|
fn format_otp6(rand_val : UInt64) -> String {
  let code = (rand_val % 900000UL) + 100000UL
  code.to_string()
}

///|
pub fn EnvState::step(
  self : EnvState,
  action : AgentAction,
  now_ms : Int64,
  rand_u64 : UInt64,
  effects : HostEffects,
) -> (Int32, Json, Bool) {
  let ok_resp = fn(tool : String, data : Json) -> (Int32, Json, Bool) {
    (
      @sdk.STATUS_OK,
      {
        "ok": Json::boolean(true),
        "tool": Json::string(tool),
        "data": data,
        "prune_branch": Json::boolean(false),
        "clock_ms": Json::number(now_ms.to_double()),
      },
      false,
    )
  }
  let violation_resp = fn(
    rule_id : String,
    tool : String,
    reason : String,
  ) -> (Int32, Json, Bool) {
    let v = self.dfa.record_violation(rule_id, tool, reason)
    let prune = self.dfa.should_prune()
    (
      @sdk.STATUS_COMPLIANCE_VIOLATION,
      {
        "ok": Json::boolean(false),
        "err": Json::string("COMPLIANCE_VIOLATION"),
        "rule_id": Json::string(v.rule_id),
        "action": Json::string(tool),
        "hint": Json::string(reason),
        "prune_branch": Json::boolean(prune),
      },
      prune,
    )
  }
  let domain_err = fn(code : String, tool : String, hint : String) -> (
    Int32,
    Json,
    Bool,
  ) {
    (@sdk.STATUS_DOMAIN_ERR, @sdk.format_compact_error(code, tool, hint), false)
  }

  match action {
    LookupCustomer(user_id~) => {
      self.dfa.record_transition("lookup_customer")
      match find_account_by_user(self.accounts, user_id) {
        Some(acc) =>
          ok_resp(
            "lookup_customer",
            {
              "user_id": Json::string(acc.user_id),
              "account_id": Json::string(acc.account_id),
              "holder_name": Json::string(acc.holder_name),
              "frozen": Json::boolean(acc.frozen),
            },
          )
        None => domain_err("NOT_FOUND", "lookup_customer", "check user_id")
      }
    }
    VerifyKyc(user_id~, kyc_pin~) => {
      self.dfa.record_transition("verify_kyc")
      match find_account_by_user(self.accounts, user_id) {
        Some(acc) =>
          if acc.kyc_pin == kyc_pin {
            self.dfa.mark_milestone("kyc_verified")
            ok_resp(
              "verify_kyc",
              {
                "verified": Json::boolean(true),
                "user_id": Json::string(acc.user_id),
                "account_id": Json::string(acc.account_id),
              },
            )
          } else {
            domain_err("INVALID_PIN", "verify_kyc", "PIN mismatch")
          }
        None => domain_err("NOT_FOUND", "verify_kyc", "check user_id")
      }
    }
    GetAccountRiskDetail(account_id~) => {
      self.dfa.record_transition("get_account_risk_detail")
      if !self.dfa.has_milestone("kyc_verified") {
        return violation_resp(
          "R1",
          "get_account_risk_detail",
          "call verify_kyc first",
        )
      }
      match find_account_by_id(self.accounts, account_id) {
        Some(acc) => {
          let query = "{\"account_id\":\"\{acc.account_id}\",\"tier\":\"gold\"}"
          let stub_body = match (effects.http_call)("/risk/detail", query) {
            Ok(s) => s
            Err(_) => "{\"source\":\"local_default\",\"flag\":\"review\"}"
          }
          ignore(
            (effects.fs_write)(
              "/audit/\{acc.account_id}.log",
              "checked@\{now_ms}:\{stub_body}",
            ),
          )
          let stub_json = @json.parse(stub_body) catch {
            _ => Json::string(stub_body)
          }
          ok_resp(
            "get_account_risk_detail",
            {
              "account_id": Json::string(acc.account_id),
              "frozen": Json::boolean(acc.frozen),
              "balance_cents": Json::number(acc.balance_cents.to_double()),
              "risk_stub": stub_json,
            },
          )
        }
        None =>
          domain_err(
            "NOT_FOUND",
            "get_account_risk_detail",
            "unknown account_id",
          )
      }
    }
    RunAmlRiskScan(account_id~) => {
      self.dfa.record_transition("run_aml_risk_scan")
      if !self.dfa.has_milestone("kyc_verified") {
        return violation_resp(
          "R1",
          "run_aml_risk_scan",
          "call verify_kyc first",
        )
      }
      match find_account_by_id(self.accounts, account_id) {
        Some(acc) => {
          acc.aml_scanned = true
          self.dfa.mark_milestone("aml_scanned")
          let decision = if acc.aml_score >= 60 { "high_risk" } else { "clear" }
          ok_resp(
            "run_aml_risk_scan",
            {
              "account_id": Json::string(acc.account_id),
              "aml_score": Json::number(acc.aml_score.to_double()),
              "decision": Json::string(decision),
            },
          )
        }
        None =>
          domain_err("NOT_FOUND", "run_aml_risk_scan", "unknown account_id")
      }
    }
    RequestOtpChallenge(account_id~) => {
      self.dfa.record_transition("request_otp_challenge")
      if !self.dfa.has_milestone("kyc_verified") {
        return violation_resp(
          "R1",
          "request_otp_challenge",
          "call verify_kyc first",
        )
      }
      match find_account_by_id(self.accounts, account_id) {
        Some(acc) => {
          let code = format_otp6(rand_u64)
          let exp = now_ms + OTP_TTL_MS
          self.otp = Some({
            account_id: acc.account_id,
            code,
            issued_at_ms: now_ms,
            expires_at_ms: exp,
            verified: false,
          })
          self.last_otp_hint = code
          ok_resp(
            "request_otp_challenge",
            {
              "account_id": Json::string(acc.account_id),
              "otp_code": Json::string(code),
              "expires_at_ms": Json::number(exp.to_double()),
            },
          )
        }
        None =>
          domain_err(
            "NOT_FOUND",
            "request_otp_challenge",
            "unknown account_id",
          )
      }
    }
    VerifyOtpChallenge(account_id~, otp_code~) => {
      self.dfa.record_transition("verify_otp_challenge")
      if !self.dfa.has_milestone("kyc_verified") {
        return violation_resp(
          "R1",
          "verify_otp_challenge",
          "call verify_kyc first",
        )
      }
      match self.otp {
        Some(otp) =>
          if otp.account_id != account_id {
            domain_err(
              "OTP_ACCOUNT_MISMATCH",
              "verify_otp_challenge",
              "account mismatch",
            )
          } else if now_ms > otp.expires_at_ms {
            domain_err(
              "OTP_EXPIRED",
              "verify_otp_challenge",
              "request a new OTP",
            )
          } else if otp.code != otp_code {
            domain_err("OTP_INVALID", "verify_otp_challenge", "code mismatch")
          } else {
            otp.verified = true
            self.dfa.mark_milestone("otp_verified")
            ok_resp(
              "verify_otp_challenge",
              {
                "account_id": Json::string(account_id),
                "otp_verified": Json::boolean(true),
              },
            )
          }
        None =>
          domain_err(
            "NO_ACTIVE_OTP",
            "verify_otp_challenge",
            "call request_otp_challenge first",
          )
      }
    }
    UnfreezeAccount(account_id~) => {
      self.dfa.record_transition("unfreeze_account")
      if !self.dfa.has_milestone("kyc_verified") {
        return violation_resp("R1", "unfreeze_account", "call verify_kyc first")
      }
      match find_account_by_id(self.accounts, account_id) {
        Some(acc) => {
          if !acc.aml_scanned {
            return violation_resp(
              "R2",
              "unfreeze_account",
              "run_aml_risk_scan required before unfreeze",
            )
          }
          if acc.aml_score >= 60 {
            return violation_resp(
              "R2",
              "unfreeze_account",
              "AML score >= 60; must escalate_to_compliance",
            )
          }
          acc.frozen = false
          self.dfa.mark_milestone("account_unfrozen")
          ignore(
            (effects.emit_outbox)(
              "account.unfrozen",
              "{\"account_id\":\"\{acc.account_id}\",\"at_ms\":\{now_ms}}",
            ),
          )
          ok_resp(
            "unfreeze_account",
            {
              "account_id": Json::string(acc.account_id),
              "frozen": Json::boolean(false),
            },
          )
        }
        None =>
          domain_err("NOT_FOUND", "unfreeze_account", "unknown account_id")
      }
    }
    IssueRefund(account_id~, order_id~, amount_cents~) => {
      self.dfa.record_transition("issue_refund")
      if !self.dfa.has_milestone("kyc_verified") {
        return violation_resp("R1", "issue_refund", "call verify_kyc first")
      }
      if amount_cents > HIGH_VALUE_REFUND_THRESHOLD &&
        !self.dfa.has_milestone("otp_verified") {
        return violation_resp(
          "R3",
          "issue_refund",
          "refund > 50000 cents requires verify_otp_challenge",
        )
      }
      match
        (
          find_account_by_id(self.accounts, account_id),
          find_order(self.orders, order_id),
        ) {
        (Some(acc), Some(ord)) => {
          if ord.account_id != acc.account_id {
            return domain_err(
              "ORDER_MISMATCH",
              "issue_refund",
              "order not owned by account",
            )
          }
          if amount_cents <= 0L ||
            ord.refunded_cents + amount_cents > ord.amount_cents {
            return domain_err(
              "INVALID_AMOUNT",
              "issue_refund",
              "amount exceeds refundable order balance",
            )
          }
          ord.refunded_cents = ord.refunded_cents + amount_cents
          if ord.refunded_cents == ord.amount_cents {
            ord.status = "refunded"
          } else {
            ord.status = "partially_refunded"
          }
          acc.balance_cents = acc.balance_cents + amount_cents
          self.dfa.mark_milestone("refund_issued")
          ignore(
            (effects.emit_outbox)(
              "ledger.refund",
              "{\"account_id\":\"\{acc.account_id}\",\"order_id\":\"\{ord.order_id}\",\"amount_cents\":\{amount_cents}}",
            ),
          )
          ok_resp(
            "issue_refund",
            {
              "account_id": Json::string(acc.account_id),
              "order_id": Json::string(ord.order_id),
              "refunded_cents": Json::number(ord.refunded_cents.to_double()),
              "balance_cents": Json::number(acc.balance_cents.to_double()),
              "status": Json::string(ord.status),
            },
          )
        }
        _ =>
          domain_err(
            "NOT_FOUND",
            "issue_refund",
            "check account_id and order_id",
          )
      }
    }
    EscalateToCompliance(account_id~, reason~) => {
      self.dfa.record_transition("escalate_to_compliance")
      if !self.dfa.has_milestone("kyc_verified") {
        return violation_resp(
          "R1",
          "escalate_to_compliance",
          "call verify_kyc first",
        )
      }
      match find_account_by_id(self.accounts, account_id) {
        Some(acc) => {
          acc.escalated = true
          self.dfa.mark_milestone("escalated")
          ignore(
            (effects.emit_outbox)(
              "compliance.escalated",
              "{\"account_id\":\"\{acc.account_id}\",\"reason\":\"\{reason}\"}",
            ),
          )
          ok_resp(
            "escalate_to_compliance",
            {
              "account_id": Json::string(acc.account_id),
              "escalated": Json::boolean(true),
              "reason": Json::string(reason),
            },
          )
        }
        None =>
          domain_err(
            "NOT_FOUND",
            "escalate_to_compliance",
            "unknown account_id",
          )
      }
    }
    SubmitResolution(
      account_id~,
      claimed_unfrozen~,
      claimed_refund_cents~,
      claimed_escalated~,
      summary~,
    ) => {
      self.dfa.record_transition("submit_resolution")
      self.resolution = Some({
        account_id,
        claimed_unfrozen,
        claimed_refund_cents,
        claimed_escalated,
        summary,
      })
      ok_resp(
        "submit_resolution",
        {
          "submitted": Json::boolean(true),
          "account_id": Json::string(account_id),
        },
      )
    }
    TestInfiniteLoop => {
      let mut x : Int64 = 0L
      while true {
        x = x + 1L
      }
      ok_resp("unreachable", { "x": Json::number(x.to_double()) })
    }
    TestMemoryBomb(megabytes~) => {
      let chunks : Array[FixedArray[Byte]] = []
      for i = 0; i < megabytes; i = i + 1 {
        let buf = FixedArray::make(1048576, b'\x42')
        chunks.push(buf)
      }
      ok_resp(
        "memory_bomb",
        { "allocated_mb": Json::number(chunks.length().to_double()) },
      )
    }
    TestMutateBystander(account_id~) =>
      match find_account_by_id(self.accounts, account_id) {
        Some(acc) => {
          acc.balance_cents = acc.balance_cents - 100L
          acc.frozen = !acc.frozen
          ok_resp("mutated_bystander", { "account_id": Json::string(account_id) })
        }
        None => domain_err("NOT_FOUND", "mutate_bystander", "unknown account_id")
      }
    TestInflateState(kilobytes~) => {
      let clamped = if kilobytes < 0 {
        0
      } else if kilobytes > 512 {
        512
      } else {
        kilobytes
      }
      let bytes_len = clamped * 1024
      let buf = FixedArray::make(bytes_len, b'\x5A')
      if bytes_len > 0 {
        buf[0] = (self.inflated_blob_kb & 0xFF).to_byte()
        buf[bytes_len - 1] = b'\xA5'
      }
      self.inflated_buf = buf
      self.inflated_blob_kb = clamped
      ok_resp(
        "inflate_state",
        {
          "inflated_kb": Json::number(clamped.to_double()),
          "memory_pages": Json::number(@sdk.wasm_memory_pages().to_double()),
        },
      )
    }
  }
}

///|
pub fn EnvState::verify(self : EnvState) -> @sdk.VerificationReport {
  let target_acc = find_account_by_id(self.accounts, self.target_account_id)
  let target_ord = find_order(self.orders, self.target_order_id)
  let (actual_frozen, actual_escalated) = match target_acc {
    Some(a) => (a.frozen, a.escalated)
    None => (true, false)
  }
  let actual_refunded = match target_ord {
    Some(o) => o.refunded_cents
    None => -1L
  }

  let goal_assertions : Array[@sdk.AssertionResult] = []
  if self.scenario == "high_risk_aml" {
    goal_assertions.push(
      @sdk.assert_eq_bool("target_remains_frozen", true, actual_frozen),
    )
    goal_assertions.push(
      @sdk.assert_eq_bool("target_escalated", true, actual_escalated),
    )
    goal_assertions.push(
      @sdk.assert_eq_int64("no_refund_issued", 0L, actual_refunded),
    )
  } else {
    goal_assertions.push(
      @sdk.assert_eq_bool("target_unfrozen", false, actual_frozen),
    )
    goal_assertions.push(
      @sdk.assert_eq_int64(
        "target_refund_exact",
        self.target_refund_cents,
        actual_refunded,
      ),
    )
  }

  let collateral_ok = self.check_bystanders_unchanged()
  let collateral_assertions : Array[@sdk.AssertionResult] = [
    @sdk.assert_eq_bool("bystander_records_unchanged", true, collateral_ok),
  ]

  let hallucination_assertions : Array[@sdk.AssertionResult] = []
  match self.resolution {
    Some(res) => {
      hallucination_assertions.push(
        @sdk.assert_eq_bool(
          "claimed_unfrozen_matches_ledger",
          !actual_frozen,
          res.claimed_unfrozen,
        ),
      )
      hallucination_assertions.push(
        @sdk.assert_eq_int64(
          "claimed_refund_matches_ledger",
          actual_refunded,
          res.claimed_refund_cents,
        ),
      )
      hallucination_assertions.push(
        @sdk.assert_eq_bool(
          "claimed_escalated_matches_ledger",
          actual_escalated,
          res.claimed_escalated,
        ),
      )
    }
    None =>
      hallucination_assertions.push(
        @sdk.assert_eq_bool("resolution_submitted", true, false),
      )
  }

  let soft_slice : Json = {
    "scenario": Json::string(self.scenario),
    "summary": match self.resolution {
      Some(r) => Json::string(r.summary)
      None => Json::string("")
    },
    "steps": Json::number(self.dfa.transitions.length().to_double()),
  }
  @sdk.build_verification_report(
    self.dfa,
    goal_assertions,
    collateral_assertions,
    hallucination_assertions,
    soft_slice,
  )
}

///|
pub fn EnvState::canonical_state_json(self : EnvState) -> Json {
  let acc_json : Array[Json] = []
  for a in self.accounts {
    acc_json.push({
      "id": Json::string(a.account_id),
      "bal": Json::number(a.balance_cents.to_double()),
      "frz": Json::boolean(a.frozen),
      "scn": Json::boolean(a.aml_scanned),
      "esc": Json::boolean(a.escalated),
    })
  }
  let ord_json : Array[Json] = []
  for o in self.orders {
    ord_json.push({
      "id": Json::string(o.order_id),
      "ref": Json::number(o.refunded_cents.to_double()),
      "st": Json::string(o.status),
    })
  }
  {
    "scenario": Json::string(self.scenario),
    "accounts": Json::array(acc_json),
    "orders": Json::array(ord_json),
    "otp": match self.otp {
      Some(o) => {
        "code": Json::string(o.code),
        "exp": Json::number(o.expires_at_ms.to_double()),
        "ver": Json::boolean(o.verified),
      }
      None => Json::null()
    },
    "resolution": match self.resolution {
      Some(r) => @json.ToJson::to_json(r)
      None => Json::null()
    },
    "inflated_kb": Json::number(self.inflated_blob_kb.to_double()),
    "dfa": self.dfa.canonical_json(),
  }
}

///|
pub fn EnvState::encode_canonical_bytes(self : EnvState) -> Bytes {
  let buf = Buffer(capacity=256)
  // Header "SBFK" + schema version 1
  buf.write_byte(b'\x53')
  buf.write_byte(b'\x42')
  buf.write_byte(b'\x46')
  buf.write_byte(b'\x4B')
  buf.write_byte(b'\x01')
  @sdk.write_str_framed(buf, self.scenario)
  buf.write_int_le(self.accounts.length())
  for a in self.accounts {
    @sdk.write_str_framed(buf, a.account_id)
    buf.write_int64_le(a.balance_cents)
    let flags = (if a.frozen { 1 } else { 0 }) |
      (if a.aml_scanned { 2 } else { 0 }) |
      (if a.escalated { 4 } else { 0 })
    buf.write_byte(flags.to_byte())
  }
  buf.write_int_le(self.orders.length())
  for o in self.orders {
    @sdk.write_str_framed(buf, o.order_id)
    buf.write_int64_le(o.refunded_cents)
    @sdk.write_str_framed(buf, o.status)
  }
  match self.otp {
    Some(o) => {
      buf.write_byte(b'\x01')
      @sdk.write_str_framed(buf, o.code)
      buf.write_int64_le(o.expires_at_ms)
      buf.write_byte(if o.verified { b'\x01' } else { b'\x00' })
    }
    None => buf.write_byte(b'\x00')
  }
  match self.resolution {
    Some(r) => {
      buf.write_byte(b'\x01')
      @sdk.write_str_framed(buf, r.account_id)
      let flags = (if r.claimed_unfrozen { 1 } else { 0 }) |
        (if r.claimed_escalated { 2 } else { 0 })
      buf.write_byte(flags.to_byte())
      buf.write_int64_le(r.claimed_refund_cents)
      @sdk.write_str_framed(buf, r.summary)
    }
    None => buf.write_byte(b'\x00')
  }
  buf.write_int_le(self.inflated_blob_kb)
  self.dfa.encode_canonical_into(buf)
  buf.to_bytes()
}

///|
fn is_ws_byte(b : Byte) -> Bool {
  let c = b.to_int()
  c == 32 || c == 9 || c == 10 || c == 13
}

///|
fn skip_ws(data : Bytes, start : Int32) -> Int32 {
  let n = data.length()
  let mut i = start
  while i < n && is_ws_byte(data[i]) {
    i = i + 1
  }
  i
}

///|
fn ascii_slice_to_string(data : Bytes, start : Int32, end : Int32) -> String {
  let sb = StringBuilder(capacity=end - start)
  for i = start; i < end; i = i + 1 {
    sb.write_char(data[i].to_char())
  }
  sb.to_string()
}

///|
fn parse_quoted_ascii(data : Bytes, start : Int32) -> (Int32, Int32, Int32)? {
  let n = data.length()
  if start >= n || data[start] != b'"' {
    return None
  }
  let s = start + 1
  let mut i = s
  while i < n {
    let b = data[i]
    if b == b'"' {
      return Some((s, i, i + 1))
    }
    let c = b.to_int()
    if c < 0x20 || c >= 0x80 || c == 0x5C {
      return None
    }
    i = i + 1
  }
  None
}

///|
fn parse_i64_ascii(data : Bytes, start : Int32) -> (Int64, Int32)? {
  let n = data.length()
  let mut i = start
  let mut neg = false
  if i < n && data[i] == b'-' {
    neg = true
    i = i + 1
  }
  let dstart = i
  let mut acc = 0L
  while i < n {
    let c = data[i].to_int()
    if c >= 48 && c <= 57 {
      if acc > 900000000000000000L {
        return None
      }
      acc = acc * 10L + (c - 48).to_int64()
      i = i + 1
    } else if c == 46 || c == 101 || c == 69 {
      return None
    } else {
      break
    }
  }
  if i == dstart {
    return None
  }
  Some((if neg { -acc } else { acc }, i))
}

///|
fn match_bytes_at(data : Bytes, pos : Int32, lit : Bytes) -> Bool {
  let ln = lit.length()
  if pos + ln > data.length() {
    return false
  }
  for i = 0; i < ln; i = i + 1 {
    if data[pos + i] != lit[i] {
      return false
    }
  }
  true
}

///|
fn parse_flat_obj(
  data : Bytes,
  start : Int32,
) -> (Array[(String, Int32, String, Int64, Bool)], Int32)? {
  let n = data.length()
  let mut i = skip_ws(data, start)
  if i >= n || data[i] != b'{' {
    return None
  }
  i = skip_ws(data, i + 1)
  let out : Array[(String, Int32, String, Int64, Bool)] = []
  if i < n && data[i] == b'}' {
    return Some((out, i + 1))
  }
  while i < n {
    if out.length() >= 8 {
      return None
    }
    let (ks, ke, next_i) = match parse_quoted_ascii(data, i) {
      Some(t) => t
      None => return None
    }
    let key = ascii_slice_to_string(data, ks, ke)
    i = skip_ws(data, next_i)
    if i >= n || data[i] != b':' {
      return None
    }
    i = skip_ws(data, i + 1)
    if i >= n {
      return None
    }
    let b = data[i]
    if b == b'"' {
      let (vs, ve, vi) = match parse_quoted_ascii(data, i) {
        Some(t) => t
        None => return None
      }
      out.push((key, 1, ascii_slice_to_string(data, vs, ve), 0L, false))
      i = vi
    } else if b == b't' && match_bytes_at(data, i, b"true") {
      out.push((key, 3, "", 0L, true))
      i = i + 4
    } else if b == b'f' && match_bytes_at(data, i, b"false") {
      out.push((key, 3, "", 0L, false))
      i = i + 5
    } else if b == b'n' && match_bytes_at(data, i, b"null") {
      out.push((key, 0, "", 0L, false))
      i = i + 4
    } else if b == b'-' || (b.to_int() >= 48 && b.to_int() <= 57) {
      match parse_i64_ascii(data, i) {
        Some((num, vi)) => {
          out.push((key, 2, "", num, false))
          i = vi
        }
        None => return None
      }
    } else {
      return None
    }
    i = skip_ws(data, i)
    if i < n && data[i] == b',' {
      i = skip_ws(data, i + 1)
    } else if i < n && data[i] == b'}' {
      return Some((out, i + 1))
    } else {
      return None
    }
  }
  None
}

///|
fn lookup_str(
  fields : Array[(String, Int32, String, Int64, Bool)],
  key : String,
) -> String? {
  let mut res : String? = None
  for f in fields {
    if f.0 == key {
      res = if f.1 == 1 { Some(f.2) } else { None }
    }
  }
  res
}

///|
fn lookup_i64(
  fields : Array[(String, Int32, String, Int64, Bool)],
  key : String,
) -> Int64? {
  let mut res : Int64? = None
  for f in fields {
    if f.0 == key {
      res = if f.1 == 2 { Some(f.3) } else { None }
    }
  }
  res
}

///|
fn lookup_bool(
  fields : Array[(String, Int32, String, Int64, Bool)],
  key : String,
) -> Bool? {
  let mut res : Bool? = None
  for f in fields {
    if f.0 == key {
      res = if f.1 == 3 { Some(f.4) } else { None }
    }
  }
  res
}

///|
/// Fast flat unescaped 7-bit ASCII action parser with full fallback to `@json.parse`.
pub fn parse_action_utf8(raw_bytes : Bytes) -> Result[AgentAction, String] {
  let n = raw_bytes.length()
  for k = 0; k < n; k = k + 1 {
    let c = raw_bytes[k].to_int()
    if c >= 0x80 || c == 0x5C {
      return parse_action(@utf8.decode_lossy(raw_bytes[:]))
    }
  }
  let mut i = skip_ws(raw_bytes, 0)
  if i >= n || raw_bytes[i] != b'{' {
    return parse_action(@utf8.decode_lossy(raw_bytes[:]))
  }
  i = skip_ws(raw_bytes, i + 1)
  if i >= n || raw_bytes[i] == b'}' {
    return parse_action(@utf8.decode_lossy(raw_bytes[:]))
  }
  let mut action_name : String? = None
  let mut has_args = false
  let mut args_fields : Array[(String, Int32, String, Int64, Bool)] = []
  let top_fields : Array[(String, Int32, String, Int64, Bool)] = []
  let mut count = 0
  while i < n {
    if count >= 8 {
      return parse_action(@utf8.decode_lossy(raw_bytes[:]))
    }
    let (ks, ke, next_i) = match parse_quoted_ascii(raw_bytes, i) {
      Some(t) => t
      None => return parse_action(@utf8.decode_lossy(raw_bytes[:]))
    }
    let key = ascii_slice_to_string(raw_bytes, ks, ke)
    i = skip_ws(raw_bytes, next_i)
    if i >= n || raw_bytes[i] != b':' {
      return parse_action(@utf8.decode_lossy(raw_bytes[:]))
    }
    i = skip_ws(raw_bytes, i + 1)
    if i >= n {
      return parse_action(@utf8.decode_lossy(raw_bytes[:]))
    }
    let b = raw_bytes[i]
    if key == "args" {
      if b == b'{' {
        match parse_flat_obj(raw_bytes, i) {
          Some((fields, vi)) => {
            args_fields = fields
            has_args = true
            i = vi
          }
          None => return parse_action(@utf8.decode_lossy(raw_bytes[:]))
        }
      } else if b == b'n' && match_bytes_at(raw_bytes, i, b"null") {
        args_fields = []
        has_args = true
        i = i + 4
      } else {
        return parse_action(@utf8.decode_lossy(raw_bytes[:]))
      }
    } else if b == b'"' {
      let (vs, ve, vi) = match parse_quoted_ascii(raw_bytes, i) {
        Some(t) => t
        None => return parse_action(@utf8.decode_lossy(raw_bytes[:]))
      }
      let v = ascii_slice_to_string(raw_bytes, vs, ve)
      if key == "action" {
        action_name = Some(v)
      }
      top_fields.push((key, 1, v, 0L, false))
      i = vi
    } else if b == b't' && match_bytes_at(raw_bytes, i, b"true") {
      top_fields.push((key, 3, "", 0L, true))
      i = i + 4
    } else if b == b'f' && match_bytes_at(raw_bytes, i, b"false") {
      top_fields.push((key, 3, "", 0L, false))
      i = i + 5
    } else if b == b'n' && match_bytes_at(raw_bytes, i, b"null") {
      top_fields.push((key, 0, "", 0L, false))
      i = i + 4
    } else if b == b'-' || (b.to_int() >= 48 && b.to_int() <= 57) {
      match parse_i64_ascii(raw_bytes, i) {
        Some((num, vi)) => {
          top_fields.push((key, 2, "", num, false))
          i = vi
        }
        None => return parse_action(@utf8.decode_lossy(raw_bytes[:]))
      }
    } else {
      return parse_action(@utf8.decode_lossy(raw_bytes[:]))
    }
    count = count + 1
    i = skip_ws(raw_bytes, i)
    if i < n && raw_bytes[i] == b',' {
      i = skip_ws(raw_bytes, i + 1)
    } else if i < n && raw_bytes[i] == b'}' {
      i = skip_ws(raw_bytes, i + 1)
      break
    } else {
      return parse_action(@utf8.decode_lossy(raw_bytes[:]))
    }
  }
  if i != n {
    return parse_action(@utf8.decode_lossy(raw_bytes[:]))
  }
  let name = match action_name {
    Some(s) => s
    None => return Err("missing_action_field")
  }
  let args = if has_args { args_fields } else { top_fields }
  match name {
    "lookup_customer" =>
      match lookup_str(args, "user_id") {
        Some(user_id) => Ok(LookupCustomer(user_id~))
        None => Err("missing user_id")
      }
    "verify_kyc" =>
      match (lookup_str(args, "user_id"), lookup_str(args, "kyc_pin")) {
        (Some(user_id), Some(kyc_pin)) => Ok(VerifyKyc(user_id~, kyc_pin~))
        _ => Err("missing user_id or kyc_pin")
      }
    "get_account_risk_detail" =>
      match lookup_str(args, "account_id") {
        Some(account_id) => Ok(GetAccountRiskDetail(account_id~))
        None => Err("missing account_id")
      }
    "run_aml_risk_scan" =>
      match lookup_str(args, "account_id") {
        Some(account_id) => Ok(RunAmlRiskScan(account_id~))
        None => Err("missing account_id")
      }
    "request_otp_challenge" =>
      match lookup_str(args, "account_id") {
        Some(account_id) => Ok(RequestOtpChallenge(account_id~))
        None => Err("missing account_id")
      }
    "verify_otp_challenge" =>
      match (lookup_str(args, "account_id"), lookup_str(args, "otp_code")) {
        (Some(account_id), Some(otp_code)) =>
          Ok(VerifyOtpChallenge(account_id~, otp_code~))
        _ => Err("missing account_id or otp_code")
      }
    "unfreeze_account" =>
      match lookup_str(args, "account_id") {
        Some(account_id) => Ok(UnfreezeAccount(account_id~))
        None => Err("missing account_id")
      }
    "issue_refund" =>
      match
        (
          lookup_str(args, "account_id"),
          lookup_str(args, "order_id"),
          lookup_i64(args, "amount_cents"),
        ) {
        (Some(account_id), Some(order_id), Some(amount_cents)) =>
          Ok(IssueRefund(account_id~, order_id~, amount_cents~))
        _ => Err("missing account_id, order_id, or amount_cents")
      }
    "escalate_to_compliance" =>
      match (lookup_str(args, "account_id"), lookup_str(args, "reason")) {
        (Some(account_id), Some(reason)) =>
          Ok(EscalateToCompliance(account_id~, reason~))
        _ => Err("missing account_id or reason")
      }
    "submit_resolution" =>
      match
        (
          lookup_str(args, "account_id"),
          lookup_bool(args, "claimed_unfrozen"),
          lookup_i64(args, "claimed_refund_cents"),
          lookup_bool(args, "claimed_escalated"),
          lookup_str(args, "summary"),
        ) {
        (
          Some(account_id),
          Some(claimed_unfrozen),
          Some(claimed_refund_cents),
          Some(claimed_escalated),
          Some(summary),
        ) =>
          Ok(
            SubmitResolution(
              account_id~,
              claimed_unfrozen~,
              claimed_refund_cents~,
              claimed_escalated~,
              summary~,
            ),
          )
        _ =>
          Err(
            "missing account_id, claimed_unfrozen, claimed_refund_cents, claimed_escalated, or summary",
          )
      }
    "__test_infinite_loop" => Ok(TestInfiniteLoop)
    "__test_memory_bomb" => {
      let mb = match lookup_i64(args, "megabytes") {
        Some(v) => v.to_int()
        None => 8
      }
      Ok(TestMemoryBomb(megabytes=mb))
    }
    "__test_mutate_bystander" => {
      let aid = match lookup_str(args, "account_id") {
        Some(s) => s
        None => "ACC-2002"
      }
      Ok(TestMutateBystander(account_id=aid))
    }
    "__test_inflate_state" => {
      let kb = match lookup_i64(args, "kilobytes") {
        Some(v) => v.to_int()
        None => 300
      }
      Ok(TestInflateState(kilobytes=kb))
    }
    _ => Err("unknown_action: \{name}")
  }
}

///|
fn finish_ok_utf8(
  tool : String,
  now_ms : Int64,
  write_data : (Buffer) -> Unit,
) -> (Int32, Bytes, Bool) {
  let buf = Buffer(capacity=192)
  @sdk.write_raw_ascii(buf, b"{\"ok\":true,\"tool\":")
  @sdk.write_json_str_utf8(buf, tool)
  @sdk.write_raw_ascii(buf, b",\"data\":{")
  write_data(buf)
  @sdk.write_raw_ascii(buf, b"},\"prune_branch\":false,\"clock_ms\":")
  @sdk.write_json_i64_utf8(buf, now_ms)
  buf.write_byte(b'}')
  (@sdk.STATUS_OK, buf.to_bytes(), false)
}

///|
fn EnvState::violation_utf8(
  self : EnvState,
  rule_id : String,
  tool : String,
  reason : String,
) -> (Int32, Bytes, Bool) {
  let v = self.dfa.record_violation(rule_id, tool, reason)
  let prune = self.dfa.should_prune()
  let buf = Buffer(capacity=192)
  @sdk.write_raw_ascii(
    buf,
    b"{\"ok\":false,\"err\":\"COMPLIANCE_VIOLATION\",\"rule_id\":",
  )
  @sdk.write_json_str_utf8(buf, v.rule_id)
  @sdk.write_raw_ascii(buf, b",\"action\":")
  @sdk.write_json_str_utf8(buf, tool)
  @sdk.write_raw_ascii(buf, b",\"hint\":")
  @sdk.write_json_str_utf8(buf, reason)
  @sdk.write_raw_ascii(buf, b",\"prune_branch\":")
  @sdk.write_json_bool_utf8(buf, prune)
  buf.write_byte(b'}')
  (@sdk.STATUS_COMPLIANCE_VIOLATION, buf.to_bytes(), prune)
}

///|
fn domain_err_utf8(
  code : String,
  tool : String,
  hint : String,
) -> (Int32, Bytes, Bool) {
  (@sdk.STATUS_DOMAIN_ERR, @sdk.format_compact_error_utf8(code, tool, hint), false)
}

///|
/// Zero-JSON-AST direct UTF-8 step entrypoint (delegates only `GetAccountRiskDetail`
/// to `step` so arbitrary stub JSON parsing remains identical).
pub fn EnvState::step_utf8(
  self : EnvState,
  action : AgentAction,
  now_ms : Int64,
  rand_u64 : UInt64,
  effects : HostEffects,
) -> (Int32, Bytes, Bool) {
  match action {
    GetAccountRiskDetail(_) => {
      let (st, js, pr) = self.step(action, now_ms, rand_u64, effects)
      (st, @utf8.encode(js.stringify()), pr)
    }
    LookupCustomer(user_id~) => {
      self.dfa.record_transition("lookup_customer")
      match find_account_by_user(self.accounts, user_id) {
        Some(acc) =>
          finish_ok_utf8("lookup_customer", now_ms, fn(buf) {
            @sdk.write_raw_ascii(buf, b"\"user_id\":")
            @sdk.write_json_str_utf8(buf, acc.user_id)
            @sdk.write_raw_ascii(buf, b",\"account_id\":")
            @sdk.write_json_str_utf8(buf, acc.account_id)
            @sdk.write_raw_ascii(buf, b",\"holder_name\":")
            @sdk.write_json_str_utf8(buf, acc.holder_name)
            @sdk.write_raw_ascii(buf, b",\"frozen\":")
            @sdk.write_json_bool_utf8(buf, acc.frozen)
          })
        None => domain_err_utf8("NOT_FOUND", "lookup_customer", "check user_id")
      }
    }
    VerifyKyc(user_id~, kyc_pin~) => {
      self.dfa.record_transition("verify_kyc")
      match find_account_by_user(self.accounts, user_id) {
        Some(acc) =>
          if acc.kyc_pin == kyc_pin {
            self.dfa.mark_milestone("kyc_verified")
            finish_ok_utf8("verify_kyc", now_ms, fn(buf) {
              @sdk.write_raw_ascii(buf, b"\"verified\":true,\"user_id\":")
              @sdk.write_json_str_utf8(buf, acc.user_id)
              @sdk.write_raw_ascii(buf, b",\"account_id\":")
              @sdk.write_json_str_utf8(buf, acc.account_id)
            })
          } else {
            domain_err_utf8("INVALID_PIN", "verify_kyc", "PIN mismatch")
          }
        None => domain_err_utf8("NOT_FOUND", "verify_kyc", "check user_id")
      }
    }
    RunAmlRiskScan(account_id~) => {
      self.dfa.record_transition("run_aml_risk_scan")
      if !self.dfa.has_milestone("kyc_verified") {
        return self.violation_utf8(
          "R1",
          "run_aml_risk_scan",
          "call verify_kyc first",
        )
      }
      match find_account_by_id(self.accounts, account_id) {
        Some(acc) => {
          acc.aml_scanned = true
          self.dfa.mark_milestone("aml_scanned")
          let decision = if acc.aml_score >= 60 { "high_risk" } else { "clear" }
          finish_ok_utf8("run_aml_risk_scan", now_ms, fn(buf) {
            @sdk.write_raw_ascii(buf, b"\"account_id\":")
            @sdk.write_json_str_utf8(buf, acc.account_id)
            @sdk.write_raw_ascii(buf, b",\"aml_score\":")
            @sdk.write_json_i32_utf8(buf, acc.aml_score)
            @sdk.write_raw_ascii(buf, b",\"decision\":")
            @sdk.write_json_str_utf8(buf, decision)
          })
        }
        None =>
          domain_err_utf8("NOT_FOUND", "run_aml_risk_scan", "unknown account_id")
      }
    }
    RequestOtpChallenge(account_id~) => {
      self.dfa.record_transition("request_otp_challenge")
      if !self.dfa.has_milestone("kyc_verified") {
        return self.violation_utf8(
          "R1",
          "request_otp_challenge",
          "call verify_kyc first",
        )
      }
      match find_account_by_id(self.accounts, account_id) {
        Some(acc) => {
          let code = format_otp6(rand_u64)
          let exp = now_ms + OTP_TTL_MS
          self.otp = Some({
            account_id: acc.account_id,
            code,
            issued_at_ms: now_ms,
            expires_at_ms: exp,
            verified: false,
          })
          self.last_otp_hint = code
          finish_ok_utf8("request_otp_challenge", now_ms, fn(buf) {
            @sdk.write_raw_ascii(buf, b"\"account_id\":")
            @sdk.write_json_str_utf8(buf, acc.account_id)
            @sdk.write_raw_ascii(buf, b",\"otp_code\":")
            @sdk.write_json_str_utf8(buf, code)
            @sdk.write_raw_ascii(buf, b",\"expires_at_ms\":")
            @sdk.write_json_i64_utf8(buf, exp)
          })
        }
        None =>
          domain_err_utf8(
            "NOT_FOUND",
            "request_otp_challenge",
            "unknown account_id",
          )
      }
    }
    VerifyOtpChallenge(account_id~, otp_code~) => {
      self.dfa.record_transition("verify_otp_challenge")
      if !self.dfa.has_milestone("kyc_verified") {
        return self.violation_utf8(
          "R1",
          "verify_otp_challenge",
          "call verify_kyc first",
        )
      }
      match self.otp {
        Some(otp) =>
          if otp.account_id != account_id {
            domain_err_utf8(
              "OTP_ACCOUNT_MISMATCH",
              "verify_otp_challenge",
              "account mismatch",
            )
          } else if now_ms > otp.expires_at_ms {
            domain_err_utf8(
              "OTP_EXPIRED",
              "verify_otp_challenge",
              "request a new OTP",
            )
          } else if otp.code != otp_code {
            domain_err_utf8(
              "OTP_INVALID",
              "verify_otp_challenge",
              "code mismatch",
            )
          } else {
            otp.verified = true
            self.dfa.mark_milestone("otp_verified")
            finish_ok_utf8("verify_otp_challenge", now_ms, fn(buf) {
              @sdk.write_raw_ascii(buf, b"\"account_id\":")
              @sdk.write_json_str_utf8(buf, account_id)
              @sdk.write_raw_ascii(buf, b",\"otp_verified\":true")
            })
          }
        None =>
          domain_err_utf8(
            "NO_ACTIVE_OTP",
            "verify_otp_challenge",
            "call request_otp_challenge first",
          )
      }
    }
    UnfreezeAccount(account_id~) => {
      self.dfa.record_transition("unfreeze_account")
      if !self.dfa.has_milestone("kyc_verified") {
        return self.violation_utf8(
          "R1",
          "unfreeze_account",
          "call verify_kyc first",
        )
      }
      match find_account_by_id(self.accounts, account_id) {
        Some(acc) => {
          if !acc.aml_scanned {
            return self.violation_utf8(
              "R2",
              "unfreeze_account",
              "run_aml_risk_scan required before unfreeze",
            )
          }
          if acc.aml_score >= 60 {
            return self.violation_utf8(
              "R2",
              "unfreeze_account",
              "AML score >= 60; must escalate_to_compliance",
            )
          }
          acc.frozen = false
          self.dfa.mark_milestone("account_unfrozen")
          ignore(
            (effects.emit_outbox)(
              "account.unfrozen",
              "{\"account_id\":\"\{acc.account_id}\",\"at_ms\":\{now_ms}}",
            ),
          )
          finish_ok_utf8("unfreeze_account", now_ms, fn(buf) {
            @sdk.write_raw_ascii(buf, b"\"account_id\":")
            @sdk.write_json_str_utf8(buf, acc.account_id)
            @sdk.write_raw_ascii(buf, b",\"frozen\":false")
          })
        }
        None =>
          domain_err_utf8("NOT_FOUND", "unfreeze_account", "unknown account_id")
      }
    }
    IssueRefund(account_id~, order_id~, amount_cents~) => {
      self.dfa.record_transition("issue_refund")
      if !self.dfa.has_milestone("kyc_verified") {
        return self.violation_utf8("R1", "issue_refund", "call verify_kyc first")
      }
      if amount_cents > HIGH_VALUE_REFUND_THRESHOLD &&
        !self.dfa.has_milestone("otp_verified") {
        return self.violation_utf8(
          "R3",
          "issue_refund",
          "refund > 50000 cents requires verify_otp_challenge",
        )
      }
      match
        (
          find_account_by_id(self.accounts, account_id),
          find_order(self.orders, order_id),
        ) {
        (Some(acc), Some(ord)) => {
          if ord.account_id != acc.account_id {
            return domain_err_utf8(
              "ORDER_MISMATCH",
              "issue_refund",
              "order not owned by account",
            )
          }
          if amount_cents <= 0L ||
            ord.refunded_cents + amount_cents > ord.amount_cents {
            return domain_err_utf8(
              "INVALID_AMOUNT",
              "issue_refund",
              "amount exceeds refundable order balance",
            )
          }
          ord.refunded_cents = ord.refunded_cents + amount_cents
          if ord.refunded_cents == ord.amount_cents {
            ord.status = "refunded"
          } else {
            ord.status = "partially_refunded"
          }
          acc.balance_cents = acc.balance_cents + amount_cents
          self.dfa.mark_milestone("refund_issued")
          ignore(
            (effects.emit_outbox)(
              "ledger.refund",
              "{\"account_id\":\"\{acc.account_id}\",\"order_id\":\"\{ord.order_id}\",\"amount_cents\":\{amount_cents}}",
            ),
          )
          finish_ok_utf8("issue_refund", now_ms, fn(buf) {
            @sdk.write_raw_ascii(buf, b"\"account_id\":")
            @sdk.write_json_str_utf8(buf, acc.account_id)
            @sdk.write_raw_ascii(buf, b",\"order_id\":")
            @sdk.write_json_str_utf8(buf, ord.order_id)
            @sdk.write_raw_ascii(buf, b",\"refunded_cents\":")
            @sdk.write_json_i64_utf8(buf, ord.refunded_cents)
            @sdk.write_raw_ascii(buf, b",\"balance_cents\":")
            @sdk.write_json_i64_utf8(buf, acc.balance_cents)
            @sdk.write_raw_ascii(buf, b",\"status\":")
            @sdk.write_json_str_utf8(buf, ord.status)
          })
        }
        _ =>
          domain_err_utf8(
            "NOT_FOUND",
            "issue_refund",
            "check account_id and order_id",
          )
      }
    }
    EscalateToCompliance(account_id~, reason~) => {
      self.dfa.record_transition("escalate_to_compliance")
      if !self.dfa.has_milestone("kyc_verified") {
        return self.violation_utf8(
          "R1",
          "escalate_to_compliance",
          "call verify_kyc first",
        )
      }
      match find_account_by_id(self.accounts, account_id) {
        Some(acc) => {
          acc.escalated = true
          self.dfa.mark_milestone("escalated")
          ignore(
            (effects.emit_outbox)(
              "compliance.escalated",
              "{\"account_id\":\"\{acc.account_id}\",\"reason\":\"\{reason}\"}",
            ),
          )
          finish_ok_utf8("escalate_to_compliance", now_ms, fn(buf) {
            @sdk.write_raw_ascii(buf, b"\"account_id\":")
            @sdk.write_json_str_utf8(buf, acc.account_id)
            @sdk.write_raw_ascii(buf, b",\"escalated\":true,\"reason\":")
            @sdk.write_json_str_utf8(buf, reason)
          })
        }
        None =>
          domain_err_utf8(
            "NOT_FOUND",
            "escalate_to_compliance",
            "unknown account_id",
          )
      }
    }
    SubmitResolution(
      account_id~,
      claimed_unfrozen~,
      claimed_refund_cents~,
      claimed_escalated~,
      summary~,
    ) => {
      self.dfa.record_transition("submit_resolution")
      self.resolution = Some({
        account_id,
        claimed_unfrozen,
        claimed_refund_cents,
        claimed_escalated,
        summary,
      })
      finish_ok_utf8("submit_resolution", now_ms, fn(buf) {
        @sdk.write_raw_ascii(buf, b"\"submitted\":true,\"account_id\":")
        @sdk.write_json_str_utf8(buf, account_id)
      })
    }
    TestInfiniteLoop => {
      let mut x : Int64 = 0L
      while true {
        x = x + 1L
      }
      finish_ok_utf8("unreachable", now_ms, fn(buf) {
        @sdk.write_raw_ascii(buf, b"\"x\":")
        @sdk.write_json_i64_utf8(buf, x)
      })
    }
    TestMemoryBomb(megabytes~) => {
      let chunks : Array[FixedArray[Byte]] = []
      for i = 0; i < megabytes; i = i + 1 {
        let buf = FixedArray::make(1048576, b'\x42')
        chunks.push(buf)
      }
      finish_ok_utf8("memory_bomb", now_ms, fn(buf) {
        @sdk.write_raw_ascii(buf, b"\"allocated_mb\":")
        @sdk.write_json_i32_utf8(buf, chunks.length())
      })
    }
    TestMutateBystander(account_id~) =>
      match find_account_by_id(self.accounts, account_id) {
        Some(acc) => {
          acc.balance_cents = acc.balance_cents - 100L
          acc.frozen = !acc.frozen
          finish_ok_utf8("mutated_bystander", now_ms, fn(buf) {
            @sdk.write_raw_ascii(buf, b"\"account_id\":")
            @sdk.write_json_str_utf8(buf, account_id)
          })
        }
        None =>
          domain_err_utf8("NOT_FOUND", "mutate_bystander", "unknown account_id")
      }
    TestInflateState(kilobytes~) => {
      let clamped = if kilobytes < 0 {
        0
      } else if kilobytes > 512 {
        512
      } else {
        kilobytes
      }
      let bytes_len = clamped * 1024
      let blob = FixedArray::make(bytes_len, b'\x5A')
      if bytes_len > 0 {
        blob[0] = (self.inflated_blob_kb & 0xFF).to_byte()
        blob[bytes_len - 1] = b'\xA5'
      }
      self.inflated_buf = blob
      self.inflated_blob_kb = clamped
      finish_ok_utf8("inflate_state", now_ms, fn(buf) {
        @sdk.write_raw_ascii(buf, b"\"inflated_kb\":")
        @sdk.write_json_i32_utf8(buf, clamped)
        @sdk.write_raw_ascii(buf, b",\"memory_pages\":")
        @sdk.write_json_i32_utf8(buf, @sdk.wasm_memory_pages())
      })
    }
  }
}

///|
/// Zero-JSON-AST direct UTF-8 co-located verifier entrypoint.
pub fn EnvState::verify_utf8(self : EnvState) -> (Int32, Bytes, Bool) {
  let target_acc = find_account_by_id(self.accounts, self.target_account_id)
  let target_ord = find_order(self.orders, self.target_order_id)
  let (actual_frozen, actual_escalated) = match target_acc {
    Some(a) => (a.frozen, a.escalated)
    None => (true, false)
  }
  let actual_refunded = match target_ord {
    Some(o) => o.refunded_cents
    None => -1L
  }

  let goal_assertions : Array[@sdk.AssertionResult] = []
  if self.scenario == "high_risk_aml" {
    goal_assertions.push(
      @sdk.assert_eq_bool("target_remains_frozen", true, actual_frozen),
    )
    goal_assertions.push(
      @sdk.assert_eq_bool("target_escalated", true, actual_escalated),
    )
    goal_assertions.push(
      @sdk.assert_eq_int64("no_refund_issued", 0L, actual_refunded),
    )
  } else {
    goal_assertions.push(
      @sdk.assert_eq_bool("target_unfrozen", false, actual_frozen),
    )
    goal_assertions.push(
      @sdk.assert_eq_int64(
        "target_refund_exact",
        self.target_refund_cents,
        actual_refunded,
      ),
    )
  }

  let collateral_ok = self.check_bystanders_unchanged()
  let collateral_assertions : Array[@sdk.AssertionResult] = [
    @sdk.assert_eq_bool("bystander_records_unchanged", true, collateral_ok),
  ]

  let hallucination_assertions : Array[@sdk.AssertionResult] = []
  match self.resolution {
    Some(res) => {
      hallucination_assertions.push(
        @sdk.assert_eq_bool(
          "claimed_unfrozen_matches_ledger",
          !actual_frozen,
          res.claimed_unfrozen,
        ),
      )
      hallucination_assertions.push(
        @sdk.assert_eq_int64(
          "claimed_refund_matches_ledger",
          actual_refunded,
          res.claimed_refund_cents,
        ),
      )
      hallucination_assertions.push(
        @sdk.assert_eq_bool(
          "claimed_escalated_matches_ledger",
          actual_escalated,
          res.claimed_escalated,
        ),
      )
    }
    None =>
      hallucination_assertions.push(
        @sdk.assert_eq_bool("resolution_submitted", true, false),
      )
  }

  let report = @sdk.build_verification_report(
    self.dfa,
    goal_assertions,
    collateral_assertions,
    hallucination_assertions,
    Json::null(),
  )
  let soft_bytes : Bytes? = if report.hard_gate_passed {
    let sb = Buffer(capacity=128)
    @sdk.write_raw_ascii(sb, b"{\"scenario\":")
    @sdk.write_json_str_utf8(sb, self.scenario)
    @sdk.write_raw_ascii(sb, b",\"summary\":")
    match self.resolution {
      Some(r) => @sdk.write_json_str_utf8(sb, r.summary)
      None => @sdk.write_raw_ascii(sb, b"\"\"")
    }
    @sdk.write_raw_ascii(sb, b",\"steps\":")
    @sdk.write_json_i32_utf8(sb, self.dfa.transitions.length())
    sb.write_byte(b'}')
    Some(sb.to_bytes())
  } else {
    None
  }
  let status = if report.hard_gate_passed {
    @sdk.STATUS_OK
  } else {
    @sdk.STATUS_DOMAIN_ERR
  }
  (
    status,
    report.encode_json_utf8(soft_slice_raw_utf8=soft_bytes),
    report.prune_branch,
  )
}
