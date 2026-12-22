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
  let mut i = 0
  let limit = n - 3
  while i < limit {
    let w = data[i].to_int() |
      (data[i + 1].to_int() << 8) |
      (data[i + 2].to_int() << 16) |
      (data[i + 3].to_int() << 24)
    mem_store32(addr + i, w)
    i = i + 4
  }
  while i < n {
    mem_store8(addr + i, data[i].to_int())
    i = i + 1
  }
  n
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
  let mut i = 0
  let limit = len - 3
  while i < limit {
    let w = mem_load32(addr + i)
    buf[i] = (w & 0xFF).to_byte()
    buf[i + 1] = ((w >> 8) & 0xFF).to_byte()
    buf[i + 2] = ((w >> 16) & 0xFF).to_byte()
    buf[i + 3] = ((w >> 24) & 0xFF).to_byte()
    i = i + 4
  }
  while i < len {
    buf[i] = mem_load8_u(addr + i).to_byte()
    i = i + 1
  }
  Bytes::from_array(buf[:])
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
    buf.write_byte(b'"')
    for i = 0; i < len; i = i + 1 {
      buf.write_byte(s.at(i).to_byte())
    }
    buf.write_byte(b'"')
  } else {
    buf.write_string_utf8(Json::string(s).stringify()[:])
  }
}

///|
pub fn read_utf8(addr : Int32, len : Int32) -> String {
  let bytes = read_bytes_from_mem(addr, len)
  @utf8.decode_lossy(bytes[:])
}
