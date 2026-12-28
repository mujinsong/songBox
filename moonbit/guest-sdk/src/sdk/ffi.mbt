///|
/// Low-level linear memory primitives and MMIO ABI constants.
/// Memory layout below heap-start-address (0x10000 = 65536 bytes):
///   [0x0000 .. 0x0040]  MMIO Control Header (64 B)
///   [0x0040 .. 0x4000]  Guest Input Scratch Buffer (16,320 B)
///   [0x4000 .. 0x6000]  Host Bus Request/Key Scratch (8,192 B)
///   [0x6000 .. 0x8000]  Host Bus Response Scratch (8,192 B)
///   [0x8000 .. 0x10000] Guest Output Scratch Buffer (32,768 B)

///|
pub const MMIO_MAGIC : Int32 = 0x53424F58 // "SBOX"

///|
pub const MMIO_VERSION : Int32 = 1

///|
pub const HDR_MAGIC : Int32 = 0x0000

///|
pub const HDR_VERSION : Int32 = 0x0004

///|
pub const HDR_ALLOC_CURSOR : Int32 = 0x0008

///|
pub const HDR_OUT_PTR : Int32 = 0x0010

///|
pub const HDR_OUT_LEN : Int32 = 0x0014

///|
pub const HDR_LAST_STATUS : Int32 = 0x0018

///|
pub const HDR_PRUNE_FLAG : Int32 = 0x001C

///|
pub const IN_BUF_BASE : Int32 = 0x0040

///|
pub const IN_BUF_CAP : Int32 = 0x3FC0

///|
pub const BUS_REQ_BASE : Int32 = 0x4000

///|
pub const BUS_REQ_CAP : Int32 = 0x2000

///|
pub const BUS_RESP_BASE : Int32 = 0x6000

///|
pub const BUS_RESP_CAP : Int32 = 0x2000

///|
pub const OUT_BUF_BASE : Int32 = 0x8000

///|
pub const OUT_BUF_CAP : Int32 = 0x8000

///|
pub const STATUS_OK : Int32 = 0

///|
pub const STATUS_DOMAIN_ERR : Int32 = 1

///|
pub const STATUS_COMPLIANCE_VIOLATION : Int32 = 2

///|
pub const STATUS_PROTOCOL_ERR : Int32 = 3

///|
pub extern "wasm" fn mem_load8_u(addr : Int32) -> Int32 =
  #|(func (param i32) (result i32) local.get 0 i32.load8_u)

///|
pub extern "wasm" fn mem_store8(addr : Int32, val : Int32) -> Unit =
  #|(func (param i32 i32) local.get 0 local.get 1 i32.store8)

///|
pub extern "wasm" fn mem_load32(addr : Int32) -> Int32 =
  #|(func (param i32) (result i32) local.get 0 i32.load)

///|
pub extern "wasm" fn mem_store32(addr : Int32, val : Int32) -> Unit =
  #|(func (param i32 i32) local.get 0 local.get 1 i32.store)

///|
pub extern "wasm" fn mem_store64(addr : Int32, val : Int64) -> Unit =
  #|(func (param i32 i64) local.get 0 local.get 1 i64.store)

///|
#borrow(src)
pub extern "wasm" fn mem_copy_from_bytes(
  dst : Int32,
  src : Bytes,
  len : Int32,
) -> Unit =
  #|(func (param i32 i32 i32) local.get 0 local.get 1 local.get 2 memory.copy)

///|
pub extern "wasm" fn mem_copy(dst : Int32, src : Int32, len : Int32) -> Unit =
  #|(func (param i32 i32 i32) local.get 0 local.get 1 local.get 2 memory.copy)

///|
pub extern "wasm" fn mem_fill(dst : Int32, val : Int32, len : Int32) -> Unit =
  #|(func (param i32 i32 i32) local.get 0 local.get 1 local.get 2 memory.fill)

///|
pub fn mem_copy_clamped(
  pos : Int32,
  limit : Int32,
  src : Int32,
  src_len : Int32,
) -> Int32 {
  let rem = limit - pos
  if rem <= 0 || src_len <= 0 {
    return pos
  }
  let n = if src_len <= rem { src_len } else { rem }
  mem_copy(pos, src, n)
  pos + n
}

///|
#borrow(src)
pub extern "wasm" fn mem_copy_from_string_utf16le(
  dst : Int32,
  src : String,
  byte_len : Int32,
) -> Unit =
  #|(func (param i32 i32 i32) local.get 0 local.get 1 local.get 2 memory.copy)

///|
#borrow(buf)
pub extern "wasm" fn fixed_bytes_ptr(buf : FixedArray[Byte]) -> Int32 =
  #|(func (param i32) (result i32) local.get 0)

///|
fn unsafe_u16_to_string(buf : FixedArray[UInt16]) -> String = "%string.unsafe_from_uint16_fixedarray"

///|
pub extern "wasm" fn wasm_memory_pages() -> Int32 =
  #|(func (result i32) memory.size)

///|
pub fn write_bytes_prefix_to_mem(
  addr : Int32,
  data : Bytes,
  max_len : Int32,
) -> Int32 {
  let raw_len = data.length()
  let n = if raw_len <= max_len { raw_len } else { max_len }
  if n <= 0 {
    return 0
  }
  mem_copy_from_bytes(addr, data, n)
  n
}

///|
pub fn mem_write_raw(pos : Int32, limit : Int32, lit : Bytes) -> Int32 {
  let rem = limit - pos
  if rem <= 0 {
    return pos
  }
  let raw_len = lit.length()
  let n = if raw_len <= rem { raw_len } else { rem }
  if n > 0 {
    mem_copy_from_bytes(pos, lit, n)
  }
  pos + n
}

///|
pub fn mem_write_byte(pos : Int32, limit : Int32, b : Int32) -> Int32 {
  if pos < limit {
    mem_store8(pos, b)
    pos + 1
  } else {
    pos
  }
}

///|
pub fn mem_write_i32_le(pos : Int32, limit : Int32, v : Int32) -> Int32 {
  if pos <= limit && limit - pos >= 4 {
    mem_store32(pos, v)
    pos + 4
  } else {
    let mut p = pos
    let mut x = v
    while p < limit {
      mem_store8(p, x & 0xFF)
      x = x >> 8
      p = p + 1
    }
    p
  }
}

///|
pub fn mem_write_i64_le(pos : Int32, limit : Int32, v : Int64) -> Int32 {
  if pos <= limit && limit - pos >= 8 {
    mem_store64(pos, v)
    pos + 8
  } else {
    let mut p = pos
    let mut x = v
    while p < limit {
      mem_store8(p, (x & 0xFFL).to_int())
      x = x >> 8
      p = p + 1
    }
    p
  }
}

///|
pub fn mem_write_str_framed(pos : Int32, limit : Int32, s : String) -> Int32 {
  let slen = s.length()
  let p1 = mem_write_i32_le(pos, limit, slen)
  let rem = limit - p1
  if rem <= 0 || slen <= 0 {
    return p1
  }
  let byte_len = if slen > 1073741823 { rem } else { slen * 2 }
  let n = if byte_len <= rem { byte_len } else { rem }
  if n > 0 {
    mem_copy_from_string_utf16le(p1, s, n)
  }
  p1 + n
}

///|
pub fn mem_write_json_bool(pos : Int32, limit : Int32, b : Bool) -> Int32 {
  if b {
    mem_write_raw(pos, limit, b"true")
  } else {
    mem_write_raw(pos, limit, b"false")
  }
}

///|
pub fn mem_write_json_i64(pos : Int32, limit : Int32, val : Int64) -> Int32 {
  if pos >= limit {
    return pos
  }
  if val == 0L {
    return mem_write_byte(pos, limit, 48)
  }
  if val == -9223372036854775808L {
    return mem_write_raw(pos, limit, b"-9223372036854775808")
  }
  let mut p = pos
  let v = if val < 0L {
    p = mem_write_byte(p, limit, 45)
    -val
  } else {
    val
  }
  if p >= limit {
    return p
  }
  if limit - p >= 20 {
    let start = p
    let mut x = v
    while x > 0L {
      mem_store8(p, (x % 10L).to_int() + 48)
      x = x / 10L
      p = p + 1
    }
    let mut lo = start
    let mut hi = p - 1
    while lo < hi {
      let a = mem_load8_u(lo)
      let b = mem_load8_u(hi)
      mem_store8(lo, b)
      mem_store8(hi, a)
      lo = lo + 1
      hi = hi - 1
    }
    p
  } else {
    let tmp = FixedArray::make(20, b'0')
    let mut x = v
    let mut idx = 20
    while x > 0L {
      idx = idx - 1
      tmp[idx] = ((x % 10L).to_int() + 48).to_byte()
      x = x / 10L
    }
    while idx < 20 && p < limit {
      mem_store8(p, tmp[idx].to_int())
      idx = idx + 1
      p = p + 1
    }
    p
  }
}

///|
pub fn mem_write_json_i32(pos : Int32, limit : Int32, val : Int32) -> Int32 {
  mem_write_json_i64(pos, limit, val.to_int64())
}

///|
pub fn mem_write_json_str(pos : Int32, limit : Int32, s : String) -> Int32 {
  let len = s.length()
  let mut simple = true
  for i = 0; i < len; i = i + 1 {
    let c = s.at(i).to_int()
    if c < 0x20 || c > 0x7E || c == 0x22 || c == 0x5C {
      simple = false
      break
    }
  }
  if simple {
    if pos <= limit && limit - pos >= 2 && len <= limit - pos - 2 {
      let mut p = pos
      mem_store8(p, 34)
      p = p + 1
      for i = 0; i < len; i = i + 1 {
        mem_store8(p, s.at(i).to_int())
        p = p + 1
      }
      mem_store8(p, 34)
      p + 1
    } else {
      let mut p = mem_write_byte(pos, limit, 34)
      for i = 0; i < len && p < limit; i = i + 1 {
        mem_store8(p, s.at(i).to_int())
        p = p + 1
      }
      mem_write_byte(p, limit, 34)
    }
  } else {
    mem_write_raw(pos, limit, @utf8.encode(Json::string(s).stringify()))
  }
}

///|
pub fn mem_write_ascii_or_utf8(pos : Int32, limit : Int32, s : String) -> Int32 {
  let len = s.length()
  let rem = limit - pos
  if rem < 0 || len > rem {
    return -1
  }
  let mut is_ascii = true
  for i = 0; i < len; i = i + 1 {
    if s.at(i).to_int() >= 0x80 {
      is_ascii = false
      break
    }
  }
  if is_ascii {
    let mut p = pos
    for i = 0; i < len; i = i + 1 {
      mem_store8(p, s.at(i).to_int())
      p = p + 1
    }
    p
  } else {
    let bytes = @utf8.encode(s)
    if bytes.length() > rem {
      return -1
    }
    mem_copy_from_bytes(pos, bytes, bytes.length())
    pos + bytes.length()
  }
}

///|
pub fn mem_write_utf8_clamped(pos : Int32, limit : Int32, s : String) -> Int32 {
  if pos >= limit {
    return pos
  }
  let len = s.length()
  let mut is_ascii = true
  for i = 0; i < len; i = i + 1 {
    if s.at(i).to_int() >= 0x80 {
      is_ascii = false
      break
    }
  }
  if is_ascii {
    let rem = limit - pos
    let n = if len <= rem { len } else { rem }
    let mut p = pos
    for i = 0; i < n; i = i + 1 {
      mem_store8(p, s.at(i).to_int())
      p = p + 1
    }
    p
  } else {
    mem_write_raw(pos, limit, @utf8.encode(s))
  }
}

///|
#borrow(lit)
pub extern "wasm" fn bytes_raw_ptr(lit : Bytes) -> Int32 =
  #|(func (param i32) (result i32) local.get 0)

///|
pub fn mem_eq_bytes(addr : Int32, len : Int32, lit : Bytes) -> Bool {
  if len != lit.length() {
    return false
  }
  let lptr = bytes_raw_ptr(lit)
  let mut i = 0
  let limit = len - 3
  let mut eq = true
  while i < limit {
    if mem_load32(addr + i) != mem_load32(lptr + i) {
      eq = false
      break
    }
    i = i + 4
  }
  if eq {
    while i < len {
      if mem_load8_u(addr + i) != mem_load8_u(lptr + i) {
        eq = false
        break
      }
      i = i + 1
    }
  }
  ignore(lit.length())
  eq
}

///|
pub fn mem_eq_ascii_str(addr : Int32, len : Int32, s : String) -> Bool {
  if len != s.length() {
    return false
  }
  for i = 0; i < len; i = i + 1 {
    if mem_load8_u(addr + i) != s.at(i).to_int() {
      return false
    }
  }
  true
}

///|
pub fn ascii_mem_to_string(addr : Int32, len : Int32) -> String {
  if len <= 0 {
    return ""
  }
  let arr : FixedArray[UInt16] = FixedArray::make(len, (0 : UInt16))
  for i = 0; i < len; i = i + 1 {
    arr.unsafe_set(i, mem_load8_u(addr + i).to_uint16())
  }
  unsafe_u16_to_string(arr)
}

///|
pub fn i64_to_decimal_string(val : Int64) -> String {
  if val == 0L {
    return "0"
  }
  if val == -9223372036854775808L {
    return "-9223372036854775808"
  }
  let neg = val < 0L
  let v = if neg { -val } else { val }
  let mut digits = 0
  let mut tmp = v
  while tmp > 0L {
    digits = digits + 1
    tmp = tmp / 10L
  }
  let total = if neg { digits + 1 } else { digits }
  let arr : FixedArray[UInt16] = FixedArray::make(total, (0 : UInt16))
  if neg {
    arr.unsafe_set(0, (45 : UInt16))
  }
  let mut x = v
  let mut pos = total
  while x > 0L {
    pos = pos - 1
    arr.unsafe_set(pos, ((x % 10L).to_int() + 48).to_uint16())
    x = x / 10L
  }
  unsafe_u16_to_string(arr)
}

///|
pub fn write_bytes_to_mem(addr : Int32, data : Bytes) -> Int32 {
  write_bytes_prefix_to_mem(addr, data, data.length())
}

///|
pub fn read_bytes_from_mem(addr : Int32, len : Int32) -> Bytes {
  if len <= 0 {
    return b""
  }
  let buf = FixedArray::make(len, b'\x00')
  mem_copy(fixed_bytes_ptr(buf), addr, len)
  ignore(buf.length())
  Bytes::from_array(buf[:])
}

///|
fn json_hex_lower(n : Int32) -> Int32 {
  if n < 10 {
    48 + n
  } else {
    87 + n
  }
}

///|
/// SWAR check: returns `true` iff all 4 little-endian bytes of `w` are in `[0x20, 0x7E]`
/// and none equals `"` (`0x22`) or `\` (`0x5C`).
fn word_is_simple_json_ascii(w : Int32) -> Bool {
  let hi : Int32 = -2139062144 // 0x80808080
  if (w & hi) != 0 {
    return false
  }
  if ((w - 0x20202020) & hi) != 0 {
    return false
  }
  let v_del = w ^ 0x7F7F7F7F
  if ((v_del - 0x01010101) & (v_del ^ -1) & hi) != 0 {
    return false
  }
  let v_q = w ^ 0x22222222
  if ((v_q - 0x01010101) & (v_q ^ -1) & hi) != 0 {
    return false
  }
  let v_bs = w ^ 0x5C5C5C5C
  ((v_bs - 0x01010101) & (v_bs ^ -1) & hi) == 0
}

///|
/// Single-pass RFC 3629 UTF-8 validator and JSON escape extra-byte counter over `[ptr .. ptr + len)`.
/// Returns `-1` on invalid UTF-8 (or overflow), `0` if raw bytes can be wrapped directly in `"..."`,
/// or `> 0` extra bytes needed for JSON escaping.
pub fn scan_json_utf8_escapes_mem(ptr : Int32, len : Int32) -> Int32 {
  if len <= 0 {
    return 0
  }
  let end = ptr + len
  let end4 = end - 3
  let mut i = ptr
  let mut extra = 0
  while i < end {
    if i < end4 && word_is_simple_json_ascii(mem_load32(i)) {
      i = i + 4
      continue
    }
    let b = mem_load8_u(i)
    if b < 0x80 {
      if b >= 0x20 && b < 0x7F && b != 0x22 && b != 0x5C {
        i = i + 1
        continue
      }
      if b == 0x22 ||
        b == 0x5C ||
        b == 0x08 ||
        b == 0x09 ||
        b == 0x0A ||
        b == 0x0C ||
        b == 0x0D {
        extra = extra + 1
      } else {
        extra = extra + 5
      }
      if extra > 1073741823 {
        return -1
      }
      i = i + 1
    } else if b >= 0xC2 && b <= 0xDF {
      if i + 1 >= end || (mem_load8_u(i + 1) & 0xC0) != 0x80 {
        return -1
      }
      i = i + 2
    } else if b == 0xE0 {
      if i + 2 >= end {
        return -1
      }
      let b1 = mem_load8_u(i + 1)
      let b2 = mem_load8_u(i + 2)
      if b1 < 0xA0 || b1 > 0xBF || (b2 & 0xC0) != 0x80 {
        return -1
      }
      i = i + 3
    } else if (b >= 0xE1 && b <= 0xEC) || b == 0xEE || b == 0xEF {
      if i + 2 >= end ||
        (mem_load8_u(i + 1) & 0xC0) != 0x80 ||
        (mem_load8_u(i + 2) & 0xC0) != 0x80 {
        return -1
      }
      i = i + 3
    } else if b == 0xED {
      if i + 2 >= end {
        return -1
      }
      let b1 = mem_load8_u(i + 1)
      let b2 = mem_load8_u(i + 2)
      if b1 < 0x80 || b1 > 0x9F || (b2 & 0xC0) != 0x80 {
        return -1
      }
      i = i + 3
    } else if b == 0xF0 {
      if i + 3 >= end {
        return -1
      }
      let b1 = mem_load8_u(i + 1)
      let b2 = mem_load8_u(i + 2)
      let b3 = mem_load8_u(i + 3)
      if b1 < 0x90 ||
        b1 > 0xBF ||
        (b2 & 0xC0) != 0x80 ||
        (b3 & 0xC0) != 0x80 {
        return -1
      }
      i = i + 4
    } else if b >= 0xF1 && b <= 0xF3 {
      if i + 3 >= end ||
        (mem_load8_u(i + 1) & 0xC0) != 0x80 ||
        (mem_load8_u(i + 2) & 0xC0) != 0x80 ||
        (mem_load8_u(i + 3) & 0xC0) != 0x80 {
        return -1
      }
      i = i + 4
    } else if b == 0xF4 {
      if i + 3 >= end {
        return -1
      }
      let b1 = mem_load8_u(i + 1)
      let b2 = mem_load8_u(i + 2)
      let b3 = mem_load8_u(i + 3)
      if b1 < 0x80 ||
        b1 > 0x8F ||
        (b2 & 0xC0) != 0x80 ||
        (b3 & 0xC0) != 0x80 {
        return -1
      }
      i = i + 4
    } else {
      return -1
    }
  }
  extra
}

///|
/// Writes JSON-escaped UTF-8 string bytes from `[src .. src + len)` directly to `dst`,
/// wrapped in double quotes, copying contiguous unescaped runs via `memory.copy`.
/// Caller must ensure `dst` has capacity for `len + scan_json_utf8_escapes_mem(src, len) + 2`.
pub fn write_json_escaped_utf8_mem(
  dst : Int32,
  src : Int32,
  len : Int32,
) -> Int32 {
  let mut p = dst
  mem_store8(p, 34)
  p = p + 1
  let end = src + len
  let end4 = end - 3
  let mut i = src
  let mut run_start = src
  while i < end {
    if i < end4 && word_is_simple_json_ascii(mem_load32(i)) {
      i = i + 4
      continue
    }
    let b = mem_load8_u(i)
    if b < 0x20 || b == 0x22 || b == 0x5C || b == 0x7F {
      if i > run_start {
        let run_len = i - run_start
        mem_copy(p, run_start, run_len)
        p = p + run_len
      }
      mem_store8(p, 92)
      if b == 0x22 {
        mem_store8(p + 1, 34)
        p = p + 2
      } else if b == 0x5C {
        mem_store8(p + 1, 92)
        p = p + 2
      } else if b == 0x08 {
        mem_store8(p + 1, 98)
        p = p + 2
      } else if b == 0x0C {
        mem_store8(p + 1, 102)
        p = p + 2
      } else if b == 0x0A {
        mem_store8(p + 1, 110)
        p = p + 2
      } else if b == 0x0D {
        mem_store8(p + 1, 114)
        p = p + 2
      } else if b == 0x09 {
        mem_store8(p + 1, 116)
        p = p + 2
      } else {
        mem_store8(p + 1, 117)
        mem_store8(p + 2, 48)
        mem_store8(p + 3, 48)
        mem_store8(p + 4, json_hex_lower(b >> 4))
        mem_store8(p + 5, json_hex_lower(b & 0x0F))
        p = p + 6
      }
      run_start = i + 1
    }
    i = i + 1
  }
  if end > run_start {
    let run_len = end - run_start
    mem_copy(p, run_start, run_len)
    p = p + run_len
  }
  mem_store8(p, 34)
  p + 1
}

///|
pub fn write_str_framed(buf : Buffer, s : String) -> Unit {
  buf.write_int_le(s.length())
  buf.write_string_utf16le(s[:])
}

///|
pub fn write_raw_ascii(buf : Buffer, lit : Bytes) -> Unit {
  buf.write_bytesview(lit[:])
}

///|
pub fn write_json_bool_utf8(buf : Buffer, b : Bool) -> Unit {
  if b {
    write_raw_ascii(buf, b"true")
  } else {
    write_raw_ascii(buf, b"false")
  }
}

///|
pub fn write_json_i64_utf8(buf : Buffer, val : Int64) -> Unit {
  if val == 0L {
    buf.write_byte(b'0')
    return
  }
  if val == -9223372036854775808L {
    buf.write_string_utf8("-9223372036854775808"[:])
    return
  }
  let v = if val < 0L {
    buf.write_byte(b'-')
    -val
  } else {
    val
  }
  let tmp = FixedArray::make(20, b'0')
  let mut x = v
  let mut pos = 20
  while x > 0L {
    pos = pos - 1
    tmp[pos] = ((x % 10L).to_int() + 48).to_byte()
    x = x / 10L
  }
  while pos < 20 {
    buf.write_byte(tmp[pos])
    pos = pos + 1
  }
}

///|
pub fn write_json_i32_utf8(buf : Buffer, val : Int32) -> Unit {
  write_json_i64_utf8(buf, val.to_int64())
}

///|
pub fn write_json_str_utf8(buf : Buffer, s : String) -> Unit {
  let len = s.length()
  let mut simple = true
  for i = 0; i < len; i = i + 1 {
    let c = s.at(i).to_int()
    if c < 0x20 || c > 0x7E || c == 0x22 || c == 0x5C {
      simple = false
      break
    }
  }
  if simple {
    if len >= 64 {
      let arr = FixedArray::make(len + 2, b'"')
      for i = 0; i < len; i = i + 1 {
        arr.unsafe_set(i + 1, s.at(i).to_byte())
      }
      buf.write_bytesview(Bytes::from_array(arr[:])[:])
    } else {
      buf.write_byte(b'"')
      for i = 0; i < len; i = i + 1 {
        buf.write_byte(s.at(i).to_byte())
      }
      buf.write_byte(b'"')
    }
  } else {
    buf.write_string_utf8(Json::string(s).stringify()[:])
  }
}

///|
pub fn read_utf8(addr : Int32, len : Int32) -> String {
  let bytes = read_bytes_from_mem(addr, len)
  @utf8.decode_lossy(bytes[:])
}

///|
/// Reusable zero-heap linear-memory JSON scanner primitives for Guest SDK routers.
pub fn json_is_ws(c : Int32) -> Bool {
  c == 32 || c == 9 || c == 10 || c == 13
}

///|
pub fn json_skip_ws_mem(pos : Int32, end : Int32) -> Int32 {
  let mut i = pos
  while end - i >= 4 && mem_load32(i) == 0x20202020 {
    i = i + 4
  }
  while i < end && json_is_ws(mem_load8_u(i)) {
    i = i + 1
  }
  i
}

///|
pub fn json_trim_ws_end_mem(start : Int32, end : Int32) -> Int32 {
  let mut e = end
  while e - start >= 4 && mem_load32(e - 4) == 0x20202020 {
    e = e - 4
  }
  while e > start && json_is_ws(mem_load8_u(e - 1)) {
    e = e - 1
  }
  e
}

///|
pub fn read_utf8_json_trimmed(addr : Int32, len : Int32) -> String {
  if len <= 0 {
    return ""
  }
  let end = addr + len
  let s = json_skip_ws_mem(addr, end)
  let e = json_trim_ws_end_mem(s, end)
  if e <= s {
    return ""
  }
  read_utf8(s, e - s)
}

///|
pub fn json_match_lit_mem(pos : Int32, end : Int32, lit : Bytes) -> Bool {
  let ln = lit.length()
  if pos > end || ln > end - pos {
    return false
  }
  mem_eq_bytes(pos, ln, lit)
}

///|
pub fn json_scan_quoted_end_mem(pos : Int32, end : Int32) -> Int32 {
  if pos >= end || mem_load8_u(pos) != 34 {
    return -1
  }
  let mut i = pos + 1
  let end4 = end - 3
  while i < end {
    if i < end4 && word_is_simple_json_ascii(mem_load32(i)) {
      i = i + 4
      continue
    }
    let c = mem_load8_u(i)
    if c == 34 {
      return i
    }
    if c < 0x20 || c >= 0x80 || c == 0x5C {
      return -1
    }
    i = i + 1
  }
  -1
}

///|
pub fn json_scan_i64_end_mem(pos : Int32, end : Int32) -> Int32 {
  let mut i = pos
  let mut neg = false
  if i < end && mem_load8_u(i) == 45 {
    neg = true
    i = i + 1
  }
  let dstart = i
  let max_div : UInt64 = 922337203685477580UL
  let max_rem : UInt64 = if neg { 8UL } else { 7UL }
  let mut acc : UInt64 = 0UL
  while i < end {
    let c = mem_load8_u(i)
    if c >= 48 && c <= 57 {
      let d = (c - 48).to_uint64()
      if acc > max_div || (acc == max_div && d > max_rem) {
        return -1
      }
      acc = acc * 10UL + d
      i = i + 1
    } else if c == 46 || c == 101 || c == 69 {
      return -1
    } else {
      break
    }
  }
  if i == dstart {
    return -1
  }
  if i - dstart > 1 && mem_load8_u(dstart) == 48 {
    return -1
  }
  i
}

///|
pub fn json_decode_i64_mem(pos : Int32, num_end : Int32) -> Int64 {
  let mut i = pos
  let mut neg = false
  if i < num_end && mem_load8_u(i) == 45 {
    neg = true
    i = i + 1
  }
  let mut acc : UInt64 = 0UL
  while i < num_end {
    let c = mem_load8_u(i)
    acc = acc * 10UL + (c - 48).to_uint64()
    i = i + 1
  }
  if neg {
    (0UL - acc).reinterpret_as_int64()
  } else {
    acc.reinterpret_as_int64()
  }
}

///|
extern "wasm" fn bits_i32_to_f64(bits : Int32) -> Double =
  #|(func (param i32) (result f64) local.get 0 f32.reinterpret_i32 f64.promote_f32)

///|
extern "wasm" fn bits_i64_to_f64(bits : Int64) -> Double =
  #|(func (param i64) (result f64) local.get 0 f64.reinterpret_i64)

///|
fn mp_read_u16_be(cur : Ref[Int32], end : Int32) -> Int32 {
  if cur.val > end || end - cur.val < 2 {
    return -1
  }
  let p = cur.val
  cur.val = p + 2
  (mem_load8_u(p) << 8) | mem_load8_u(p + 1)
}

///|
fn mp_read_u32_be_i64(cur : Ref[Int32], end : Int32) -> Int64 {
  if cur.val > end || end - cur.val < 4 {
    return -1L
  }
  let p = cur.val
  cur.val = p + 4
  (mem_load8_u(p).to_int64() << 24) |
  (mem_load8_u(p + 1).to_int64() << 16) |
  (mem_load8_u(p + 2).to_int64() << 8) |
  mem_load8_u(p + 3).to_int64()
}

///|
fn mp_read_u64_be(cur : Ref[Int32], end : Int32) -> UInt64? {
  if cur.val > end || end - cur.val < 8 {
    return None
  }
  let p = cur.val
  cur.val = p + 8
  let mut v = 0UL
  for i = 0; i < 8; i = i + 1 {
    v = (v << 8) | mem_load8_u(p + i).to_uint64()
  }
  Some(v)
}

///|
fn mp_write_f64(buf : Buffer, d : Double) -> Unit {
  if d != d || d > 1.7976931348623157e308 || d < -1.7976931348623157e308 {
    write_raw_ascii(buf, b"null")
  } else {
    let s = d.to_string()
    buf.write_string_utf8(s[:])
    if !s.contains(".") && !s.contains("e") && !s.contains("E") {
      write_raw_ascii(buf, b".0")
    }
  }
}

///|
fn mp_decode_str_len(tag : Int32, cur : Ref[Int32], end : Int32) -> Int32 {
  if tag >= 0xa0 && tag <= 0xbf {
    return tag & 0x1f
  }
  if tag == 0xd9 {
    if cur.val >= end {
      return -1
    }
    let n = mem_load8_u(cur.val)
    cur.val = cur.val + 1
    return n
  }
  if tag == 0xda {
    return mp_read_u16_be(cur, end)
  }
  if tag == 0xdb {
    let n64 = mp_read_u32_be_i64(cur, end)
    if n64 < 0L || n64 > (end - cur.val).to_int64() {
      return -1
    }
    return n64.to_int()
  }
  -1
}

///|
fn msgpack_decode_to_buf(
  cur : Ref[Int32],
  end : Int32,
  buf : Buffer,
  depth : Int32,
) -> Bool {
  if depth > 16 || cur.val >= end {
    return false
  }
  let b = mem_load8_u(cur.val)
  cur.val = cur.val + 1
  if b <= 0x7f {
    write_json_i64_utf8(buf, b.to_int64())
    return true
  }
  if b >= 0xe0 {
    write_json_i64_utf8(buf, (b - 256).to_int64())
    return true
  }
  if b >= 0xa0 && b <= 0xbf {
    let slen = b & 0x1f
    if slen > end - cur.val {
      return false
    }
    let s = read_utf8(cur.val, slen)
    cur.val = cur.val + slen
    write_json_str_utf8(buf, s)
    return true
  }
  if b >= 0x90 && b <= 0x9f {
    let count = b & 0x0f
    if count > end - cur.val {
      return false
    }
    buf.write_byte(b'[')
    for i = 0; i < count; i = i + 1 {
      if i > 0 {
        buf.write_byte(b',')
      }
      if !msgpack_decode_to_buf(cur, end, buf, depth + 1) {
        return false
      }
    }
    buf.write_byte(b']')
    return true
  }
  if b >= 0x80 && b <= 0x8f {
    let count = b & 0x0f
    if count > (end - cur.val) / 2 {
      return false
    }
    buf.write_byte(b'{')
    for i = 0; i < count; i = i + 1 {
      if i > 0 {
        buf.write_byte(b',')
      }
      if cur.val >= end {
        return false
      }
      let ktag = mem_load8_u(cur.val)
      cur.val = cur.val + 1
      let klen = mp_decode_str_len(ktag, cur, end)
      if klen < 0 || klen > end - cur.val {
        return false
      }
      let k = read_utf8(cur.val, klen)
      cur.val = cur.val + klen
      write_json_str_utf8(buf, k)
      buf.write_byte(b':')
      if !msgpack_decode_to_buf(cur, end, buf, depth + 1) {
        return false
      }
    }
    buf.write_byte(b'}')
    return true
  }
  match b {
    0xc0 => {
      write_raw_ascii(buf, b"null")
      true
    }
    0xc2 => {
      write_raw_ascii(buf, b"false")
      true
    }
    0xc3 => {
      write_raw_ascii(buf, b"true")
      true
    }
    0xca => {
      let bits = mp_read_u32_be_i64(cur, end)
      if bits < 0L {
        return false
      }
      mp_write_f64(buf, bits_i32_to_f64(bits.to_int()))
      true
    }
    0xcb =>
      match mp_read_u64_be(cur, end) {
        Some(u) => {
          mp_write_f64(buf, bits_i64_to_f64(u.reinterpret_as_int64()))
          true
        }
        None => false
      }
    0xcc => {
      if cur.val >= end {
        return false
      }
      let v = mem_load8_u(cur.val)
      cur.val = cur.val + 1
      write_json_i64_utf8(buf, v.to_int64())
      true
    }
    0xcd => {
      let v = mp_read_u16_be(cur, end)
      if v < 0 {
        return false
      }
      write_json_i64_utf8(buf, v.to_int64())
      true
    }
    0xce => {
      let v = mp_read_u32_be_i64(cur, end)
      if v < 0L {
        return false
      }
      write_json_i64_utf8(buf, v)
      true
    }
    0xcf =>
      match mp_read_u64_be(cur, end) {
        Some(u) => {
          if u <= 9223372036854775807UL {
            write_json_i64_utf8(buf, u.reinterpret_as_int64())
          } else {
            buf.write_string_utf8(u.to_string()[:])
          }
          true
        }
        None => false
      }
    0xd0 => {
      if cur.val >= end {
        return false
      }
      let raw = mem_load8_u(cur.val)
      cur.val = cur.val + 1
      let v = if raw >= 128 { raw - 256 } else { raw }
      write_json_i64_utf8(buf, v.to_int64())
      true
    }
    0xd1 => {
      let raw = mp_read_u16_be(cur, end)
      if raw < 0 {
        return false
      }
      let v = if raw >= 32768 { raw - 65536 } else { raw }
      write_json_i64_utf8(buf, v.to_int64())
      true
    }
    0xd2 => {
      let raw = mp_read_u32_be_i64(cur, end)
      if raw < 0L {
        return false
      }
      write_json_i64_utf8(buf, raw.to_int().to_int64())
      true
    }
    0xd3 =>
      match mp_read_u64_be(cur, end) {
        Some(u) => {
          write_json_i64_utf8(buf, u.reinterpret_as_int64())
          true
        }
        None => false
      }
    0xd9 | 0xda | 0xdb => {
      let slen = mp_decode_str_len(b, cur, end)
      if slen < 0 || slen > end - cur.val {
        return false
      }
      let s = read_utf8(cur.val, slen)
      cur.val = cur.val + slen
      write_json_str_utf8(buf, s)
      true
    }
    0xdc | 0xdd => {
      let count = if b == 0xdc {
        mp_read_u16_be(cur, end)
      } else {
        let c64 = mp_read_u32_be_i64(cur, end)
        if c64 < 0L || c64 > (end - cur.val).to_int64() {
          -1
        } else {
          c64.to_int()
        }
      }
      if count < 0 || count > end - cur.val {
        return false
      }
      buf.write_byte(b'[')
      for i = 0; i < count; i = i + 1 {
        if i > 0 {
          buf.write_byte(b',')
        }
        if !msgpack_decode_to_buf(cur, end, buf, depth + 1) {
          return false
        }
      }
      buf.write_byte(b']')
      true
    }
    0xde | 0xdf => {
      let count = if b == 0xde {
        mp_read_u16_be(cur, end)
      } else {
        let c64 = mp_read_u32_be_i64(cur, end)
        if c64 < 0L || c64 > ((end - cur.val) / 2).to_int64() {
          -1
        } else {
          c64.to_int()
        }
      }
      if count < 0 || count > (end - cur.val) / 2 {
        return false
      }
      buf.write_byte(b'{')
      for i = 0; i < count; i = i + 1 {
        if i > 0 {
          buf.write_byte(b',')
        }
        if cur.val >= end {
          return false
        }
        let ktag = mem_load8_u(cur.val)
        cur.val = cur.val + 1
        let klen = mp_decode_str_len(ktag, cur, end)
        if klen < 0 || klen > end - cur.val {
          return false
        }
        let k = read_utf8(cur.val, klen)
        cur.val = cur.val + klen
        write_json_str_utf8(buf, k)
        buf.write_byte(b':')
        if !msgpack_decode_to_buf(cur, end, buf, depth + 1) {
          return false
        }
      }
      buf.write_byte(b'}')
      true
    }
    _ => false
  }
}

///|
/// Decodes either a UTF-8 JSON payload (zero overhead when byte 0 < 0x80) or a
/// MessagePack map/value payload (bounded, max depth 16) into a UTF-8 JSON string.
pub fn read_payload_utf8(addr : Int32, len : Int32) -> String {
  if len <= 0 {
    return ""
  }
  let b0 = mem_load8_u(addr)
  if b0 < 0x80 && (len > 1 || b0 >= 0x20 || json_is_ws(b0)) {
    return read_utf8_json_trimmed(addr, len)
  }
  let cur = Ref(addr)
  let end = addr + len
  let cap = if len > 16384 { 32768 } else { len * 2 + 16 }
  let buf = Buffer(capacity=cap)
  if msgpack_decode_to_buf(cur, end, buf, 0) && cur.val == end {
    @utf8.decode_lossy(buf.to_bytes()[:])
  } else {
    read_utf8_json_trimmed(addr, len)
  }
}
