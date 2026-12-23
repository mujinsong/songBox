use serde::{Deserialize, Serialize};

pub const MMIO_MAGIC: u32 = 0x5342_4F58; // "SBOX"
pub const MMIO_VERSION: u32 = 1;

pub const HDR_MAGIC: usize = 0x0000;
pub const HDR_VERSION: usize = 0x0004;
pub const HDR_ALLOC_CURSOR: usize = 0x0008;
pub const HDR_OUT_PTR: usize = 0x0010;
pub const HDR_OUT_LEN: usize = 0x0014;
pub const HDR_LAST_STATUS: usize = 0x0018;
pub const HDR_PRUNE_FLAG: usize = 0x001C;

pub const MMIO_SCRATCH_END: usize = 0x10000;
pub const IN_BUF_BASE: usize = 0x0040;
pub const IN_BUF_CAP: usize = 0x3FC0;
pub const OUT_BUF_BASE: usize = 0x8000;
pub const OUT_BUF_CAP: usize = 0x8000;

pub const STATUS_OK: i32 = 0;
pub const STATUS_DOMAIN_ERR: i32 = 1;
pub const STATUS_COMPLIANCE_VIOLATION: i32 = 2;
pub const STATUS_PROTOCOL_ERR: i32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AbiCodec {
    Json,
    Msgpack,
}

impl Default for AbiCodec {
    fn default() -> Self {
        Self::Json
    }
}

impl AbiCodec {
    pub fn from_name(name: &str) -> crate::error::Result<Self> {
        match name {
            "json" => Ok(Self::Json),
            "msgpack" => Ok(Self::Msgpack),
            other => Err(crate::error::SongBoxError::InvalidArgument(format!(
                "unsupported codec: {other}"
            ))),
        }
    }

    pub fn encode_json_str<'a>(&self, json_str: &'a str) -> std::borrow::Cow<'a, [u8]> {
        match self {
            Self::Json => std::borrow::Cow::Borrowed(json_str.as_bytes()),
            Self::Msgpack => {
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(json_str) {
                    std::borrow::Cow::Owned(
                        rmp_serde::to_vec_named(&val)
                            .unwrap_or_else(|_| json_str.as_bytes().to_vec()),
                    )
                } else {
                    std::borrow::Cow::Owned(json_str.as_bytes().to_vec())
                }
            }
        }
    }

    pub fn decode_to_json_str(&self, bytes: &[u8]) -> String {
        match self {
            Self::Json => String::from_utf8_lossy(bytes).into_owned(),
            Self::Msgpack => {
                if matches!(bytes.first(), Some(b'{' | b'[' | b' ' | b'\t' | b'\r' | b'\n')) {
                    if let Ok(s) = std::str::from_utf8(bytes) {
                        if serde_json::from_str::<serde_json::Value>(s).is_ok() {
                            return s.to_owned();
                        }
                    }
                }
                if let Ok(val) = rmp_serde::from_slice::<serde_json::Value>(bytes) {
                    serde_json::to_string(&val).unwrap_or_default()
                } else {
                    String::from_utf8_lossy(bytes).into_owned()
                }
            }
        }
    }
}
