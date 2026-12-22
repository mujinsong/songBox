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
pub fn write_bytes_to_mem(addr : Int32, data : Bytes) -> Int32 {
  let len = data.length()
  for i = 0; i < len; i = i + 1 {
    mem_store8(addr + i, data[i].to_int())
  }
  len
}

///|
pub fn read_bytes_from_mem(addr : Int32, len : Int32) -> Bytes {
  if len <= 0 {
    return b""
  }
  let buf = FixedArray::make(len, b'\x00')
  for i = 0; i < len; i = i + 1 {
    buf[i] = mem_load8_u(addr + i).to_byte()
  }
  Bytes::from_array(buf[:])
}

///|
pub fn read_utf8(addr : Int32, len : Int32) -> String {
  let bytes = read_bytes_from_mem(addr, len)
  @utf8.decode_lossy(bytes[:])
}
