///|
/// Default pre-warmed tool contract stubs for Code Mode dynamic script checking.
#derive(@json.ToJson, @json.FromJson, Eq)
pub(all) struct AccountInfo {
  account_id : String
  balance_cents : Int64
  frozen : Bool
}

///|
pub fn get_account(account_id : String) -> AccountInfo? {
  if account_id == "" {
    None
  } else {
    Some({ account_id, balance_cents: 120000L, frozen: false })
  }
}

///|
pub fn issue_refund(account_id : String, amount_cents : Int64) -> Result[String, String] {
  if account_id == "" || amount_cents <= 0L {
    Err("invalid_refund_request")
  } else {
    Ok("refund_ok")
  }
}
