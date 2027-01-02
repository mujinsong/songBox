///|
/// Core Wasm linear-memory MMIO ABI runtime helpers.

///|
const MAX_DYNAMIC_INPUT_BYTES : Int32 = 262144

///|
pub fn abi_reset_header() -> Unit {
  mem_store32(HDR_MAGIC, MMIO_MAGIC)
  mem_store32(HDR_VERSION, MMIO_VERSION)
  mem_store32(HDR_ALLOC_CURSOR, IN_BUF_BASE)
  mem_store32(HDR_OUT_PTR, OUT_BUF_BASE)
  mem_store32(HDR_OUT_LEN, 0)
  mem_store32(HDR_LAST_STATUS, STATUS_OK)
  mem_store32(HDR_PRUNE_FLAG, 0)
  clear_overflow_pins()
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
  if size <= IN_BUF_BASE + IN_BUF_CAP - aligned {
    mem_store32(HDR_ALLOC_CURSOR, aligned + size)
    aligned
  } else if size <= IN_BUF_CAP {
    mem_store32(HDR_ALLOC_CURSOR, IN_BUF_BASE + size)
    IN_BUF_BASE
  } else if size <= MAX_DYNAMIC_INPUT_BYTES {
    clear_overflow_in_pin()
    let arr = FixedArray::make(size, b'\x00')
    let ptr = fixed_bytes_ptr(arr)
    overflow_in_pin.val = arr
    ptr
  } else {
    -1
  }
}

///|
pub fn abi_free(ptr : Int32, _size : Int32) -> Unit {
  mem_store32(HDR_ALLOC_CURSOR, IN_BUF_BASE)
  let in_arr = overflow_in_pin.val
  if in_arr.length() > 0 && ptr == fixed_bytes_ptr(in_arr) {
    clear_overflow_in_pin()
    return
  }
  if ptr >= OUT_BUF_BASE + OUT_BUF_CAP {
    clear_overflow_pins()
  }
}

///|
/// Commit an output written directly into `OUT_BUF_BASE` and update MMIO header fields.
/// Returns `status` code (0=Ok, 1=DomainError, 2=ComplianceViolation, 3=ProtocolError).
pub fn commit_mmio_output(
  status : Int32,
  out_len : Int32,
  prune_branch? : Bool = false,
) -> Int32 {
  match staged_overflow_slice.val {
    Some((ptr, len)) => {
      staged_overflow_slice.val = None
      clear_overflow_out_pin()
      mem_fill(OUT_BUF_BASE, 0, OUT_BUF_CAP)
      mem_store32(HDR_MAGIC, MMIO_MAGIC)
      mem_store32(HDR_VERSION, MMIO_VERSION)
      mem_store32(HDR_OUT_PTR, ptr)
      mem_store32(HDR_OUT_LEN, len)
      mem_store32(HDR_LAST_STATUS, status)
      mem_store32(HDR_PRUNE_FLAG, if prune_branch { 1 } else { 0 })
      mem_store32(HDR_ALLOC_CURSOR, IN_BUF_BASE)
      return status
    }
    None => ()
  }
  match staged_overflow_out.val {
    Some(bytes) => {
      staged_overflow_out.val = None
      clear_overflow_arr_pin()
      return commit_overflow_bytes(status, bytes, prune_branch=prune_branch)
    }
    None => ()
  }
  clear_overflow_pins()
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
let overflow_in_pin : Ref[FixedArray[Byte]] = Ref([])

///|
let overflow_out_pin : Ref[Bytes] = Ref(b"")

///|
let overflow_arr_pin : Ref[FixedArray[Byte]] = Ref([])

///|
let staged_overflow_out : Ref[Bytes?] = Ref(None)

///|
let staged_overflow_slice : Ref[(Int32, Int32)?] = Ref(None)

///|
fn clear_overflow_in_pin() -> Unit {
  let arr = overflow_in_pin.val
  if arr.length() > 0 {
    mem_fill(fixed_bytes_ptr(arr), 0, arr.length())
    ignore(arr.length())
    overflow_in_pin.val = []
  }
}

///|
fn clear_overflow_arr_pin() -> Unit {
  let arr = overflow_arr_pin.val
  if arr.length() > 0 {
    mem_fill(fixed_bytes_ptr(arr), 0, arr.length())
    ignore(arr.length())
    overflow_arr_pin.val = []
  }
}

///|
fn clear_overflow_out_pin() -> Unit {
  let b = overflow_out_pin.val
  if b.length() > 0 {
    let bptr = bytes_raw_ptr(b)
    if bptr >= OUT_BUF_BASE + OUT_BUF_CAP {
      mem_fill(bptr, 0, b.length())
    }
    ignore(b.length())
    overflow_out_pin.val = b""
  }
}

///|
fn clear_overflow_pins() -> Unit {
  clear_overflow_arr_pin()
  clear_overflow_out_pin()
  staged_overflow_out.val = None
  staged_overflow_slice.val = None
}

///|
pub fn pin_overflow_arr(arr : FixedArray[Byte]) -> Unit {
  let prev = overflow_arr_pin.val
  if prev.length() > 0 && fixed_bytes_ptr(prev) != fixed_bytes_ptr(arr) {
    clear_overflow_arr_pin()
  }
  ignore(prev.length())
  overflow_arr_pin.val = arr
}

///|
pub fn stage_pinned_overflow_slice(ptr : Int32, len : Int32) -> Int32 {
  staged_overflow_slice.val = Some((ptr, len))
  len
}

///|
pub fn stage_overflow_output(bytes : Bytes) -> Int32 {
  staged_overflow_out.val = Some(bytes)
  bytes.length()
}

///|
/// Commit an oversized read-only scratch response (`guest_verify` / `guest_canonical_state`)
/// whose payload reaches or exceeds `OUT_BUF_CAP`. Zeroes the reserved `OUT_BUF` scratch area
/// so the `[0x0000 .. 0x10000)` zero-prefix MMIO invariant holds, and pins `bytes` until the
/// host repairs linear memory back to the snapshot.
pub fn commit_overflow_bytes(
  status : Int32,
  bytes : Bytes,
  prune_branch? : Bool = false,
) -> Int32 {
  mem_fill(OUT_BUF_BASE, 0, OUT_BUF_CAP)
  let prev = overflow_out_pin.val
  if prev.length() > 0 && bytes_raw_ptr(prev) != bytes_raw_ptr(bytes) {
    clear_overflow_out_pin()
  }
  ignore(prev.length())
  overflow_out_pin.val = bytes
  mem_store32(HDR_MAGIC, MMIO_MAGIC)
  mem_store32(HDR_VERSION, MMIO_VERSION)
  mem_store32(HDR_OUT_PTR, bytes_raw_ptr(bytes))
  mem_store32(HDR_OUT_LEN, bytes.length())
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
  if staged_overflow_slice.val is None &&
    staged_overflow_out.val is None &&
    bytes.length() > OUT_BUF_CAP {
    return commit_overflow_bytes(status, bytes, prune_branch=prune_branch)
  }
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
