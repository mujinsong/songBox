///|
/// Core Wasm linear-memory MMIO ABI runtime helpers.

///|
pub fn abi_reset_header() -> Unit {
  mem_store32(HDR_MAGIC, MMIO_MAGIC)
  mem_store32(HDR_VERSION, MMIO_VERSION)
  mem_store32(HDR_ALLOC_CURSOR, IN_BUF_BASE)
  mem_store32(HDR_OUT_PTR, OUT_BUF_BASE)
  mem_store32(HDR_OUT_LEN, 0)
  mem_store32(HDR_LAST_STATUS, STATUS_OK)
  mem_store32(HDR_PRUNE_FLAG, 0)
}

///|
pub fn abi_alloc(size : Int32) -> Int32 {
  if size <= 0 {
    return IN_BUF_BASE
  }
  let mut cur = mem_load32(HDR_ALLOC_CURSOR)
  if cur < IN_BUF_BASE || cur > IN_BUF_BASE + IN_BUF_CAP {
    cur = IN_BUF_BASE
  }
  let aligned = (cur + 7) & -8
  if aligned + size <= IN_BUF_BASE + IN_BUF_CAP {
    mem_store32(HDR_ALLOC_CURSOR, aligned + size)
    aligned
  } else if size <= IN_BUF_CAP {
    mem_store32(HDR_ALLOC_CURSOR, IN_BUF_BASE + size)
    IN_BUF_BASE
  } else {
    -1
  }
}

///|
pub fn abi_free(_ptr : Int32, _size : Int32) -> Unit {
  mem_store32(HDR_ALLOC_CURSOR, IN_BUF_BASE)
}

///|
/// Commit an output written directly into `OUT_BUF_BASE` and update MMIO header fields.
/// Returns `status` code (0=Ok, 1=DomainError, 2=ComplianceViolation, 3=ProtocolError).
pub fn commit_mmio_output(
  status : Int32,
  out_len : Int32,
  prune_branch? : Bool = false,
) -> Int32 {
  let n = if out_len < 0 {
    0
  } else if out_len > OUT_BUF_CAP {
    OUT_BUF_CAP
  } else {
    out_len
  }
  mem_store32(HDR_MAGIC, MMIO_MAGIC)
  mem_store32(HDR_VERSION, MMIO_VERSION)
  mem_store32(HDR_OUT_PTR, OUT_BUF_BASE)
  mem_store32(HDR_OUT_LEN, n)
  mem_store32(HDR_LAST_STATUS, status)
  mem_store32(HDR_PRUNE_FLAG, if prune_branch { 1 } else { 0 })
  mem_store32(HDR_ALLOC_CURSOR, IN_BUF_BASE)
  status
}

///|
/// Write raw bytes into the reserved MMIO output buffer and update header fields.
/// Returns `status` code (0=Ok, 1=DomainError, 2=ComplianceViolation, 3=ProtocolError).
pub fn write_output_bytes(
  status : Int32,
  bytes : Bytes,
  prune_branch? : Bool = false,
) -> Int32 {
  let n = write_bytes_prefix_to_mem(OUT_BUF_BASE, bytes, OUT_BUF_CAP)
  commit_mmio_output(status, n, prune_branch=prune_branch)
}

///|
/// Write UTF-8 JSON output into the reserved MMIO output buffer and update header fields.
/// Returns `status` code (0=Ok, 1=DomainError, 2=ComplianceViolation, 3=ProtocolError).
pub fn write_output_utf8(
  status : Int32,
  json_str : String,
  prune_branch? : Bool = false,
) -> Int32 {
  write_output_bytes(status, @utf8.encode(json_str), prune_branch=prune_branch)
}
