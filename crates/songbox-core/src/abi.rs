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
                if let Ok(val) = serde_json::from_str::<StrictJson>(json_str) {
                    if let Ok(encoded) = rmp_serde::to_vec_named(&val) {
                        if encoded.len() == 1 && encoded[0] < 0x80 {
                            return std::borrow::Cow::Owned(vec![0xcc, encoded[0]]);
                        }
                        return std::borrow::Cow::Owned(encoded);
                    }
                }
                std::borrow::Cow::Borrowed(json_str.as_bytes())
            }
        }
    }

    pub fn decode_to_json_str(&self, bytes: &[u8]) -> String {
        match self {
            Self::Json => String::from_utf8_lossy(bytes).into_owned(),
            Self::Msgpack => {
                // In MessagePack, bytes < 0x80 are strictly 1-byte positive fixints;
                // no multi-byte MessagePack value starts with < 0x80.
                if !bytes.is_empty()
                    && bytes[0] < 0x80
                    && (bytes.len() > 1 || bytes[0].is_ascii_digit())
                {
                    if let Ok(s) = std::str::from_utf8(bytes) {
                        if serde_json::from_str::<serde_json::Value>(s).is_ok() {
                            return s.to_owned();
                        }
                    }
                }
                let mut cur = std::io::Cursor::new(bytes);
                let mut de = rmp_serde::Deserializer::new(&mut cur);
                if let Ok(val) = serde::Deserialize::deserialize(&mut de) {
                    let val: serde_json::Value = val;
                    if (cur.position() as usize) == bytes.len() {
                        return serde_json::to_string(&val).unwrap_or_default();
                    }
                }
                String::from_utf8_lossy(bytes).into_owned()
            }
        }
    }
}

enum StrictJson {
    Null,
    Bool(bool),
    I64(i64),
    U64(u64),
    F64(f64),
    Str(String),
    Arr(Vec<StrictJson>),
    Map(Vec<(String, StrictJson)>),
}

impl serde::Serialize for StrictJson {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::{SerializeMap, SerializeSeq};
        match self {
            Self::Null => serializer.serialize_unit(),
            Self::Bool(b) => serializer.serialize_bool(*b),
            Self::I64(v) => serializer.serialize_i64(*v),
            Self::U64(v) => serializer.serialize_u64(*v),
            Self::F64(v) => serializer.serialize_f64(*v),
            Self::Str(s) => serializer.serialize_str(s),
            Self::Arr(items) => {
                let mut seq = serializer.serialize_seq(Some(items.len()))?;
                for item in items {
                    seq.serialize_element(item)?;
                }
                seq.end()
            }
            Self::Map(entries) => {
                let mut map = serializer.serialize_map(Some(entries.len()))?;
                for (k, v) in entries {
                    map.serialize_entry(k, v)?;
                }
                map.end()
            }
        }
    }
}

impl<'de> serde::Deserialize<'de> for StrictJson {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct StrictVisitor;
        impl<'de> serde::de::Visitor<'de> for StrictVisitor {
            type Value = StrictJson;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("any valid JSON value without duplicate object keys")
            }

            fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
                Ok(StrictJson::Bool(v))
            }

            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(StrictJson::I64(v))
            }

            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(StrictJson::U64(v))
            }

            fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E> {
                Ok(StrictJson::F64(v))
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(StrictJson::Str(v.to_owned()))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(StrictJson::Str(v))
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(StrictJson::Null)
            }

            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(StrictJson::Null)
            }

            fn visit_some<D: serde::Deserializer<'de>>(
                self,
                deserializer: D,
            ) -> Result<Self::Value, D::Error> {
                serde::Deserialize::deserialize(deserializer)
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                let mut items = Vec::new();
                while let Some(elem) = seq.next_element()? {
                    items.push(elem);
                }
                Ok(StrictJson::Arr(items))
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut entries = Vec::new();
                let mut seen = std::collections::HashSet::new();
                while let Some((k, v)) = map.next_entry::<String, StrictJson>()? {
                    if !seen.insert(k.clone()) {
                        return Err(serde::de::Error::custom(format!("duplicate key `{k}`")));
                    }
                    entries.push((k, v));
                }
                Ok(StrictJson::Map(entries))
            }
        }
        deserializer.deserialize_any(StrictVisitor)
    }
}
