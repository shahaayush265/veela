use thiserror::Error;

/// Shared result alias for `veela` subsystems.
pub type RvResult<T> = Result<T, RvError>;

/// Top-level error categories crossing crate boundaries.
#[derive(Debug, Error)]
pub enum RvError {
    /// Requested backend or native feature flag was not compiled in or is unavailable on this host.
    #[error("backend unavailable: {backend} ({reason})")]
    BackendUnavailable {
        backend: &'static str,
        reason: &'static str,
    },

    /// Source could not be opened or probed.
    #[error("failed to open media source '{source_desc}': {detail}")]
    OpenFailed { source_desc: String, detail: String },

    /// Invalid state transition or malformed command payload.
    #[error("invalid playback operation: {0}")]
    InvalidOperation(String),

    /// Coordinator channel was closed.
    #[error("playback coordinator disconnected")]
    Disconnected,

    /// Generic I/O failure.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}
