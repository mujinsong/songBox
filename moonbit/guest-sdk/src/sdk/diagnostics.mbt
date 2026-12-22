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
