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
  let pbytes = @utf8.encode(path)
  if pbytes.length() > @sdk.BUS_REQ_CAP {
    return None
  }
  let plen = @sdk.write_bytes_to_mem(@sdk.BUS_REQ_BASE, pbytes)
  let n = host_fs_read(@sdk.BUS_REQ_BASE, plen, @sdk.BUS_RESP_BASE, @sdk.BUS_RESP_CAP)
  if n < 0 {
    None
  } else {
    Some(@sdk.read_utf8(@sdk.BUS_RESP_BASE, n))
  }
}

///|
pub fn fs_write_string(path : String, content : String) -> Bool {
  let pbytes = @utf8.encode(path)
  let dbytes = @utf8.encode(content)
  if pbytes.length() + dbytes.length() > @sdk.BUS_REQ_CAP {
    return false
  }
  let plen = @sdk.write_bytes_to_mem(@sdk.BUS_REQ_BASE, pbytes)
  let dptr = @sdk.BUS_REQ_BASE + plen
  let dlen = @sdk.write_bytes_to_mem(dptr, dbytes)
  host_fs_write(@sdk.BUS_REQ_BASE, plen, dptr, dlen) == 0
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
  if rbytes.length() > @sdk.BUS_REQ_CAP {
    return Err("req_too_large")
  }
  let rlen = @sdk.write_bytes_to_mem(@sdk.BUS_REQ_BASE, rbytes)
  let n = host_http_call(@sdk.BUS_REQ_BASE, rlen, @sdk.BUS_RESP_BASE, @sdk.BUS_RESP_CAP)
  if n < 0 {
    Err("http_stub_miss")
  } else {
    Ok(@sdk.read_utf8(@sdk.BUS_RESP_BASE, n))
  }
}

///|
pub fn emit_outbox(topic : String, payload_json : String) -> Bool {
  let tbytes = @utf8.encode(topic)
  let dbytes = @utf8.encode(payload_json)
  if tbytes.length() + dbytes.length() > @sdk.BUS_REQ_CAP {
    return false
  }
  let tlen = @sdk.write_bytes_to_mem(@sdk.BUS_REQ_BASE, tbytes)
  let dptr = @sdk.BUS_REQ_BASE + tlen
  let dlen = @sdk.write_bytes_to_mem(dptr, dbytes)
  host_emit_effect(@sdk.BUS_REQ_BASE, tlen, dptr, dlen) == 0
}
