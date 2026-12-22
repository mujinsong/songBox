///|
/// Compact LLM self-healing business error formatter (< 35 tokens).

///|
pub fn format_compact_error(
  code : String,
  action : String,
  hint : String,
) -> Json {
  {
    "ok": Json::boolean(false),
    "err": Json::string(code),
    "action": Json::string(action),
    "hint": Json::string(hint),
  }
}

///|
pub fn format_compact_error_utf8(
  code : String,
  action : String,
  hint : String,
) -> Bytes {
  let buf = Buffer(capacity=128)
  write_raw_ascii(buf, b"{\"ok\":false,\"err\":")
  write_json_str_utf8(buf, code)
  write_raw_ascii(buf, b",\"action\":")
  write_json_str_utf8(buf, action)
  write_raw_ascii(buf, b",\"hint\":")
  write_json_str_utf8(buf, hint)
  buf.write_byte(b'}')
  buf.to_bytes()
}

///|
pub fn write_compact_error_to_mem(
  out_base : Int32,
  out_cap : Int32,
  code : String,
  action : String,
  hint : String,
) -> Int32 {
  let limit = out_base + out_cap
  let mut p = mem_write_raw(out_base, limit, b"{\"ok\":false,\"err\":")
  p = mem_write_json_str(p, limit, code)
  p = mem_write_raw(p, limit, b",\"action\":")
  p = mem_write_json_str(p, limit, action)
  p = mem_write_raw(p, limit, b",\"hint\":")
  p = mem_write_json_str(p, limit, hint)
  p = mem_write_byte(p, limit, 125)
  p - out_base
}
