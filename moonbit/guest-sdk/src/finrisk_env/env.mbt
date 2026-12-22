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
    let is_empty_obj = len == 2 &&
      @sdk.mem_load8_u(ptr) == 123 &&
      @sdk.mem_load8_u(ptr + 1) == 125
    if !is_empty_obj {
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
  }
  let state = @finrisk_core.EnvState::init_scenario(
    scenario,
    short_circuit=short_circuit,
  )
  let init_clock = @host_bus.now_ms()
  let init_seed = @host_bus.random_u64()
  env_ref.val = Some(state)
  let base = @sdk.OUT_BUF_BASE
  let limit = base + @sdk.OUT_BUF_CAP
  let mut p = @sdk.mem_write_raw(base, limit, b"{\"ok\":true,\"scenario\":")
  p = @sdk.mem_write_json_str(p, limit, state.scenario)
  p = @sdk.mem_write_raw(p, limit, b",\"target_user_id\":")
  p = @sdk.mem_write_json_str(p, limit, state.target_user_id)
  p = @sdk.mem_write_raw(p, limit, b",\"target_account_id\":")
  p = @sdk.mem_write_json_str(p, limit, state.target_account_id)
  p = @sdk.mem_write_raw(p, limit, b",\"target_order_id\":")
  p = @sdk.mem_write_json_str(p, limit, state.target_order_id)
  p = @sdk.mem_write_raw(p, limit, b",\"init_clock_ms\":")
  p = @sdk.mem_write_json_i64(p, limit, init_clock)
  p = @sdk.mem_write_raw(p, limit, b",\"init_seed_lo\":")
  p = @sdk.mem_write_json_i64(
    p,
    limit,
    (init_seed & 0xFFFFFFFFUL).reinterpret_as_int64(),
  )
  p = @sdk.mem_write_byte(p, limit, 125)
  @sdk.commit_mmio_output(@sdk.STATUS_OK, p - base)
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
  let action = match @finrisk_core.parse_action_mem(ptr, len) {
    Ok(a) => a
    Err(msg) => {
      let err_len = @sdk.write_compact_error_to_mem(
        @sdk.OUT_BUF_BASE,
        @sdk.OUT_BUF_CAP,
        "PROTOCOL_ERROR",
        "guest_step",
        msg,
      )
      return @sdk.commit_mmio_output(@sdk.STATUS_PROTOCOL_ERR, err_len)
    }
  }
  let now = @host_bus.now_ms()
  let rnd = @host_bus.random_u64()
  let (status, out_len, prune) = state.step_to_mem(
    @sdk.OUT_BUF_BASE,
    @sdk.OUT_BUF_CAP,
    action,
    now,
    rnd,
    live_effects(),
  )
  @sdk.commit_mmio_output(status, out_len, prune_branch=prune)
}

///|
#export_name("guest_verify")
pub fn guest_verify(_ptr : Int32, _len : Int32) -> Int32 {
  let state = match env_ref.val {
    Some(s) => s
    None => {
      let err_len = @sdk.write_compact_error_to_mem(
        @sdk.OUT_BUF_BASE,
        @sdk.OUT_BUF_CAP,
        "UNINITIALIZED",
        "guest_verify",
        "call guest_init",
      )
      return @sdk.commit_mmio_output(@sdk.STATUS_PROTOCOL_ERR, err_len)
    }
  }
  let (status, out_len, prune) = state.verify_to_mem(
    @sdk.OUT_BUF_BASE,
    @sdk.OUT_BUF_CAP,
  )
  @sdk.commit_mmio_output(status, out_len, prune_branch=prune)
}

///|
#export_name("guest_canonical_state")
pub fn guest_canonical_state() -> Int32 {
  match env_ref.val {
    Some(s) => {
      let out_len = s.write_canonical_to_mem(
        @sdk.OUT_BUF_BASE,
        @sdk.OUT_BUF_CAP,
      )
      @sdk.commit_mmio_output(@sdk.STATUS_OK, out_len)
    }
    None => @sdk.commit_mmio_output(@sdk.STATUS_OK, 0)
  }
}
