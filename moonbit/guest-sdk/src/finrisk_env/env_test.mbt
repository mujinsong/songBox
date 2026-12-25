///|
test "r8_staged_overflow_output_and_free_pin_release" {
  @sdk.abi_reset_header()
  assert_eq(@sdk.abi_alloc(2147483647), -1)
  assert_eq(@sdk.mem_load32(@sdk.HDR_ALLOC_CURSOR), @sdk.IN_BUF_BASE)
  assert_eq(@sdk.abi_alloc(2147483600), -1)
  assert_eq(@sdk.mem_load32(@sdk.HDR_ALLOC_CURSOR), @sdk.IN_BUF_BASE)
  assert_eq(@sdk.abi_alloc(64), @sdk.IN_BUF_BASE)
  assert_eq(@sdk.mem_load32(@sdk.HDR_ALLOC_CURSOR), @sdk.IN_BUF_BASE + 64)
  @sdk.abi_reset_header()

  let pad = String::make(39980, 'x')
  let big40k = "{\"flag\":\"big40k\",\"p\":\"" + pad + "\"}"
  let big_len = big40k.length()
  assert_true(big_len >= 40000)
  let heap_arr = FixedArray::make(big_len + 512, b'\x00')
  let stub_ptr = @sdk.fixed_bytes_ptr(heap_arr) + 256
  let stub_end = @sdk.mem_write_ascii_or_utf8(
    stub_ptr,
    stub_ptr + big_len,
    big40k,
  )
  assert_eq(stub_end, stub_ptr + big_len)
  let stub_len = big_len
  let audits : Array[String] = []
  let fx : @finrisk_core.HostEffects = {
    http_call: fn(_e, _q) { Err("unused") },
    fs_write: fn(_p, _d) { false },
    emit_outbox: fn(_t, _d) { true },
    emit_outbox_mem: None,
    http_call_mem: Some(fn(_e, _qp, _ql) {
      @sdk.pin_overflow_arr(heap_arr)
      (stub_ptr, stub_len)
    }),
    fs_write_mem: Some(fn(p, dp, dl) {
      audits.push(p + "=" + @sdk.read_utf8(dp, dl))
      true
    }),
  }
  let env = @finrisk_core.EnvState::init_scenario("false_positive_refund")
  ignore(
    env.step(
      @finrisk_core.AgentAction::VerifyKyc(user_id="USR-1001", kyc_pin="4829"),
      100L,
      0UL,
      fx,
    ),
  )
  let act = @finrisk_core.AgentAction::GetAccountRiskDetail(
    account_id="ACC-1001",
  )
  let (st, out_len, prune) = env.step_to_mem(
    @sdk.OUT_BUF_BASE,
    @sdk.OUT_BUF_CAP,
    act,
    200L,
    0UL,
    fx,
  )
  let committed = @sdk.commit_mmio_output(st, out_len, prune_branch=prune)
  assert_eq(committed, @sdk.STATUS_OK)
  let real_ptr = @sdk.mem_load32(@sdk.HDR_OUT_PTR)
  let real_len = @sdk.mem_load32(@sdk.HDR_OUT_LEN)
  assert_true(real_ptr >= @sdk.OUT_BUF_BASE + @sdk.OUT_BUF_CAP)
  assert_true(real_len > 40000)
  let parsed = @json.parse(@sdk.read_utf8(real_ptr, real_len))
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
  assert_true(@sdk.mem_load8_u(stub_ptr) != 0)
  @sdk.abi_free(real_ptr, real_len)
  assert_eq(@sdk.mem_load8_u(stub_ptr), 0)
  @sdk.abi_reset_header()
  assert_eq(heap_arr.length(), big_len + 512)
}
