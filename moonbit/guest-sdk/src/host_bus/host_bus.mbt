///|
/// Deterministic host virtual bus imports from module "songbox".
/// Separated from pure SDK types so pure logic packages can run under `moon test --target wasm`.

///|
fn host_clock_now_ms() -> Int64 = "songbox" "host_clock_now_ms"

///|
fn host_random_u64() -> Int64 = "songbox" "host_random_u64"

///|
fn host_fs_read(
  path_ptr : Int32,
  path_len : Int32,
  out_ptr : Int32,
  out_cap : Int32,
) -> Int32 = "songbox" "host_fs_read"

///|
fn host_fs_write(
  path_ptr : Int32,
  path_len : Int32,
  data_ptr : Int32,
  data_len : Int32,
) -> Int32 = "songbox" "host_fs_write"

///|
fn host_http_call(
  req_ptr : Int32,
  req_len : Int32,
  out_ptr : Int32,
  out_cap : Int32,
) -> Int32 = "songbox" "host_http_call"

///|
fn host_emit_effect(
  topic_ptr : Int32,
  topic_len : Int32,
  data_ptr : Int32,
  data_len : Int32,
) -> Int32 = "songbox" "host_emit_effect"

///|
pub fn now_ms() -> Int64 {
  host_clock_now_ms()
}

///|
pub fn random_u64() -> UInt64 {
  host_random_u64().reinterpret_as_uint64()
}

///|
pub fn random_range(max : Int32) -> Int32 {
  if max <= 0 {
    return 0
  }
  let v = random_u64() % max.to_uint64()
  v.to_int()
}

///|
pub fn fs_read_string(path : String) -> String? {
  let limit = @sdk.BUS_REQ_BASE + @sdk.BUS_REQ_CAP
  let p_end = @sdk.mem_write_ascii_or_utf8(@sdk.BUS_REQ_BASE, limit, path)
  let mut pbytes : Bytes = b""
  let (p_ptr, plen) = if p_end >= 0 {
    (@sdk.BUS_REQ_BASE, p_end - @sdk.BUS_REQ_BASE)
  } else {
    pbytes = @utf8.encode(path)
    (@sdk.bytes_raw_ptr(pbytes), pbytes.length())
  }
  let n = host_fs_read(p_ptr, plen, @sdk.BUS_RESP_BASE, @sdk.BUS_RESP_CAP)
  if n >= 0 {
    ignore(pbytes.length())
    return Some(@sdk.read_utf8(@sdk.BUS_RESP_BASE, n))
  }
  if n != -2 {
    ignore(pbytes.length())
    return None
  }
  for cap in [32768, 131072, 524288] {
    let dyn_buf = FixedArray::make(cap, b'\x00')
    let d_ptr = @sdk.fixed_bytes_ptr(dyn_buf)
    let n2 = host_fs_read(p_ptr, plen, d_ptr, cap)
    if n2 >= 0 {
      let s = @sdk.read_utf8(d_ptr, n2)
      ignore(dyn_buf.length())
      ignore(pbytes.length())
      return Some(s)
    }
    ignore(dyn_buf.length())
    if n2 != -2 {
      ignore(pbytes.length())
      return None
    }
  }
  ignore(pbytes.length())
  None
}

///|
pub fn fs_write_string(path : String, content : String) -> Bool {
  let limit = @sdk.BUS_REQ_BASE + @sdk.BUS_REQ_CAP
  let p_end = @sdk.mem_write_ascii_or_utf8(@sdk.BUS_REQ_BASE, limit, path)
  if p_end < 0 {
    let pbytes = @utf8.encode(path)
    let cbytes = @utf8.encode(content)
    let rc = host_fs_write(
      @sdk.bytes_raw_ptr(pbytes),
      pbytes.length(),
      @sdk.bytes_raw_ptr(cbytes),
      cbytes.length(),
    )
    ignore(pbytes.length())
    ignore(cbytes.length())
    return rc == 0
  }
  let plen = p_end - @sdk.BUS_REQ_BASE
  let d_end = @sdk.mem_write_ascii_or_utf8(p_end, limit, content)
  if d_end < 0 {
    let cbytes = @utf8.encode(content)
    let rc = host_fs_write(
      @sdk.BUS_REQ_BASE,
      plen,
      @sdk.bytes_raw_ptr(cbytes),
      cbytes.length(),
    )
    ignore(cbytes.length())
    return rc == 0
  }
  host_fs_write(@sdk.BUS_REQ_BASE, plen, p_end, d_end - p_end) == 0
}

///|
pub fn http_call_semantic(
  endpoint : String,
  query_json : String,
) -> Result[String, String] {
  let query_val = @json.parse(query_json) catch { _ => Json::string(query_json) }
  let req_obj : Json = {
    "endpoint": Json::string(endpoint),
    "query": query_val,
  }
  let rbytes = @utf8.encode(req_obj.stringify())
  let (r_ptr, rlen) = if rbytes.length() <= @sdk.BUS_REQ_CAP {
    (@sdk.BUS_REQ_BASE, @sdk.write_bytes_to_mem(@sdk.BUS_REQ_BASE, rbytes))
  } else {
    (@sdk.bytes_raw_ptr(rbytes), rbytes.length())
  }
  let n = host_http_call(r_ptr, rlen, @sdk.BUS_RESP_BASE, @sdk.BUS_RESP_CAP)
  if n >= 0 {
    ignore(rbytes.length())
    return Ok(@sdk.read_utf8(@sdk.BUS_RESP_BASE, n))
  }
  if n != -2 {
    ignore(rbytes.length())
    return Err("http_stub_miss")
  }
  for cap in [32768, 131072, 524288] {
    let dyn_buf = FixedArray::make(cap, b'\x00')
    let d_ptr = @sdk.fixed_bytes_ptr(dyn_buf)
    let n2 = host_http_call(r_ptr, rlen, d_ptr, cap)
    if n2 >= 0 {
      let s = @sdk.read_utf8(d_ptr, n2)
      ignore(dyn_buf.length())
      ignore(rbytes.length())
      return Ok(s)
    }
    ignore(dyn_buf.length())
    if n2 != -2 {
      ignore(rbytes.length())
      return Err("http_stub_miss")
    }
  }
  ignore(rbytes.length())
  Err("http_resp_too_large")
}

///|
pub fn emit_outbox(topic : String, payload_json : String) -> Bool {
  let limit = @sdk.BUS_REQ_BASE + @sdk.BUS_REQ_CAP
  let t_end = @sdk.mem_write_ascii_or_utf8(@sdk.BUS_REQ_BASE, limit, topic)
  if t_end < 0 {
    let tbytes = @utf8.encode(topic)
    let pbytes = @utf8.encode(payload_json)
    let rc = host_emit_effect(
      @sdk.bytes_raw_ptr(tbytes),
      tbytes.length(),
      @sdk.bytes_raw_ptr(pbytes),
      pbytes.length(),
    )
    ignore(tbytes.length())
    ignore(pbytes.length())
    return rc == 0
  }
  let tlen = t_end - @sdk.BUS_REQ_BASE
  let d_end = @sdk.mem_write_ascii_or_utf8(t_end, limit, payload_json)
  if d_end < 0 {
    let pbytes = @utf8.encode(payload_json)
    let rc = host_emit_effect(
      @sdk.BUS_REQ_BASE,
      tlen,
      @sdk.bytes_raw_ptr(pbytes),
      pbytes.length(),
    )
    ignore(pbytes.length())
    return rc == 0
  }
  host_emit_effect(@sdk.BUS_REQ_BASE, tlen, t_end, d_end - t_end) == 0
}

///|
/// Zero-heap direct linear-memory HTTP semantic stub caller reading query JSON from
/// `[query_ptr .. query_ptr + query_len]` and returning `(BUS_RESP_BASE, resp_len)`,
/// `(OUT_BUF_BASE + 256, resp_len)`, or pinned heap `(arr_ptr + 256, resp_len)` with
/// 256-byte prefix and suffix headroom for zero-copy response framing.
pub fn http_call_mem(
  endpoint : String,
  query_ptr : Int32,
  query_len : Int32,
) -> (Int32, Int32) {
  if query_len < 0 {
    return (-1, -1)
  }
  let base = @sdk.BUS_REQ_BASE
  let limit = base + @sdk.BUS_REQ_CAP
  let mut p = @sdk.mem_write_raw(base, limit, b"{\"endpoint\":")
  p = @sdk.mem_write_json_str(p, limit, endpoint)
  p = @sdk.mem_write_raw(p, limit, b",\"query\":")
  let rem = limit - p
  let mut req_arr : FixedArray[Byte] = []
  let (req_ptr, req_len) = if rem > 0 && query_len <= rem - 1 {
    if query_len > 0 {
      @sdk.mem_copy(p, query_ptr, query_len)
      p = p + query_len
    }
    p = @sdk.mem_write_byte(p, limit, 125)
    (base, p - base)
  } else {
    let cap_req = query_len + endpoint.length() * 6 + 64
    if cap_req <= 0 {
      return (-1, -1)
    }
    req_arr = FixedArray::make(cap_req, b'\x00')
    let rbase = @sdk.fixed_bytes_ptr(req_arr)
    let rlimit = rbase + cap_req
    let mut rp = @sdk.mem_write_raw(rbase, rlimit, b"{\"endpoint\":")
    rp = @sdk.mem_write_json_str(rp, rlimit, endpoint)
    rp = @sdk.mem_write_raw(rp, rlimit, b",\"query\":")
    if rlimit - rp <= 0 || query_len > rlimit - rp - 1 {
      ignore(req_arr.length())
      return (-1, -1)
    }
    if query_len > 0 {
      @sdk.mem_copy(rp, query_ptr, query_len)
      rp = rp + query_len
    }
    rp = @sdk.mem_write_byte(rp, rlimit, 125)
    (rbase, rp - rbase)
  }
  let n = host_http_call(req_ptr, req_len, @sdk.BUS_RESP_BASE, @sdk.BUS_RESP_CAP)
  if n >= 0 {
    ignore(req_arr.length())
    return (@sdk.BUS_RESP_BASE, n)
  }
  if n != -2 {
    ignore(req_arr.length())
    return (-1, -1)
  }
  let big_ptr = @sdk.OUT_BUF_BASE + 256
  let big_cap = @sdk.OUT_BUF_CAP - 256
  let n2 = host_http_call(req_ptr, req_len, big_ptr, big_cap)
  if n2 >= 0 {
    ignore(req_arr.length())
    return (big_ptr, n2)
  }
  if n2 != -2 {
    ignore(req_arr.length())
    return (-1, -1)
  }
  for cap in [65536, 262144, 524288] {
    let arr = FixedArray::make(cap + 512, b'\x00')
    let big_heap_ptr = @sdk.fixed_bytes_ptr(arr) + 256
    let n3 = host_http_call(req_ptr, req_len, big_heap_ptr, cap)
    if n3 >= 0 {
      @sdk.pin_overflow_arr(arr)
      ignore(req_arr.length())
      return (big_heap_ptr, n3)
    }
    ignore(arr.length())
    if n3 != -2 {
      ignore(req_arr.length())
      return (-1, -1)
    }
  }
  ignore(req_arr.length())
  (-2, -2)
}

///|
/// Zero-heap direct linear-memory MemFS writer passing `[data_ptr .. data_ptr + data_len]`
/// straight to the host without UTF-16/UTF-8 round-tripping.
pub fn fs_write_mem(path : String, data_ptr : Int32, data_len : Int32) -> Bool {
  if data_len < 0 {
    return false
  }
  let limit = @sdk.BUS_REQ_BASE + @sdk.BUS_REQ_CAP
  let p_end = @sdk.mem_write_ascii_or_utf8(@sdk.BUS_REQ_BASE, limit, path)
  if p_end < 0 {
    let pbytes = @utf8.encode(path)
    let rc = host_fs_write(
      @sdk.bytes_raw_ptr(pbytes),
      pbytes.length(),
      data_ptr,
      data_len,
    )
    ignore(pbytes.length())
    return rc == 0
  }
  host_fs_write(@sdk.BUS_REQ_BASE, p_end - @sdk.BUS_REQ_BASE, data_ptr, data_len) == 0
}

///|
/// Zero-heap direct linear-memory outbox emitter reading payload bytes straight from
/// `[payload_ptr .. payload_ptr + payload_len]` and copying only the topic literal into `BUS_REQ_BASE`.
pub fn emit_outbox_mem(
  topic : Bytes,
  payload_ptr : Int32,
  payload_len : Int32,
) -> Bool {
  if payload_len < 0 {
    return false
  }
  if topic.length() > @sdk.BUS_REQ_CAP {
    let rc = host_emit_effect(
      @sdk.bytes_raw_ptr(topic),
      topic.length(),
      payload_ptr,
      payload_len,
    )
    ignore(topic.length())
    return rc == 0
  }
  let t_len = @sdk.write_bytes_prefix_to_mem(
    @sdk.BUS_REQ_BASE,
    topic,
    @sdk.BUS_REQ_CAP,
  )
  host_emit_effect(@sdk.BUS_REQ_BASE, t_len, payload_ptr, payload_len) == 0
}
