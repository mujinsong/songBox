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
