use thiserror::Error;

#[derive(Debug, Error)]
pub enum SongBoxError {
    #[error("environment {0} not found")]
    EnvNotFound(u64),
    #[error("snapshot {0} not found")]
    SnapshotNotFound(u64),
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
    #[error("wasm protocol error: {0}")]
    ProtocolError(String),
    #[error("wasm instrumentation error: {0}")]
    InstrumentationError(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("runtime error: {0}")]
    Runtime(#[from] anyhow::Error),
}

pub type Result<T> = std::result::Result<T, SongBoxError>;
