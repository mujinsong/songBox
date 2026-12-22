///|
/// Thin Core Wasm foreign_library ABI wrapper exposing SongBox's MMIO protocol
/// over the pure `finrisk_core` environment and `host_bus` virtual bus.

///|
let env_ref : Ref[@finrisk_core.EnvState?] = Ref(None)

///|
fn live_effects() -> @finrisk_core.HostEffects {
  {
    http_call: @host_bus.http_call_semantic,
    fs_write: @host_bus.fs_write_string,
    emit_outbox: @host_bus.emit_outbox,
  }
}

///|
#export_name("guest_alloc")
pub fn guest_alloc(size : Int32) -> Int32 {
  @sdk.abi_alloc(size)
}

///|
#export_name("guest_free")
pub fn guest_free(ptr : Int32, size : Int32) -> Unit {
  @sdk.abi_free(ptr, size)
}

///|
#export_name("guest_init")
pub fn guest_init(ptr : Int32, len : Int32) -> Int32 {
  @sdk.abi_reset_header()
  let mut scenario = "false_positive_refund"
  let mut short_circuit = true
  if len > 0 {
    let raw = @sdk.read_utf8(ptr, len)
    let parsed = @json.parse(raw) catch { _ => Json::null() }
    match parsed {
      Json::Object(m) => {
        match @finrisk_core.get_str(m, "scenario") {
          Some(s) => scenario = s
          None => ()
        }
        match @finrisk_core.get_bool(m, "short_circuit_on_violation") {
          Some(b) => short_circuit = b
          None => ()
        }
      }
      _ => ()
    }
  }
  let state = @finrisk_core.EnvState::init_scenario(
    scenario,
    short_circuit=short_circuit,
  )
  let init_clock = @host_bus.now_ms()
  let init_seed = @host_bus.random_u64()
  env_ref.val = Some(state)
  let resp : Json = {
    "ok": Json::boolean(true),
    "scenario": Json::string(state.scenario),
    "target_user_id": Json::string(state.target_user_id),
    "target_account_id": Json::string(state.target_account_id),
    "target_order_id": Json::string(state.target_order_id),
    "init_clock_ms": Json::number(init_clock.to_double()),
    "init_seed_lo": Json::number((init_seed & 0xFFFFFFFFUL).to_double()),
  }
  @sdk.write_output_utf8(@sdk.STATUS_OK, resp.stringify())
}

///|
#export_name("guest_step")
pub fn guest_step(ptr : Int32, len : Int32) -> Int32 {
  let state = match env_ref.val {
    Some(s) => s
    None => {
      let s = @finrisk_core.EnvState::init_scenario("false_positive_refund")
      env_ref.val = Some(s)
      s
    }
  }
  let raw = @sdk.read_utf8(ptr, len)
  let action = match @finrisk_core.parse_action(raw) {
    Ok(a) => a
    Err(msg) => {
      let err = @sdk.format_compact_error("PROTOCOL_ERROR", "guest_step", msg)
      return @sdk.write_output_utf8(@sdk.STATUS_PROTOCOL_ERR, err.stringify())
    }
  }
  let now = @host_bus.now_ms()
  let rnd = @host_bus.random_u64()
  let (status, resp, prune) = state.step(action, now, rnd, live_effects())
  @sdk.write_output_utf8(status, resp.stringify(), prune_branch=prune)
}

///|
#export_name("guest_verify")
pub fn guest_verify(_ptr : Int32, _len : Int32) -> Int32 {
  let state = match env_ref.val {
    Some(s) => s
    None =>
      return @sdk.write_output_utf8(
        @sdk.STATUS_PROTOCOL_ERR,
        @sdk.format_compact_error("UNINITIALIZED", "guest_verify", "call guest_init")
        .stringify(),
      )
  }
  let report = state.verify()
  let status = if report.hard_gate_passed {
    @sdk.STATUS_OK
  } else {
    @sdk.STATUS_DOMAIN_ERR
  }
  @sdk.write_output_utf8(
    status,
    @json.ToJson::to_json(report).stringify(),
    prune_branch=report.prune_branch,
  )
}

///|
#export_name("guest_canonical_state")
pub fn guest_canonical_state() -> Int32 {
  match env_ref.val {
    Some(s) => @sdk.write_output_bytes(@sdk.STATUS_OK, s.encode_canonical_bytes())
    None => @sdk.write_output_bytes(@sdk.STATUS_OK, b"")
  }
}
