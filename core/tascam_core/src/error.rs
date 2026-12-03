use thiserror::Error;

/// Errors raised by the core. Kept small and explicit so the UI can map them
/// to friendly messages and safe recovery paths.
#[derive(Debug, Error)]
pub enum CoreError {
    #[error("io error at {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },

    /// A rename would clobber an existing file — we never overwrite audio.
    #[error("target already exists: {0}")]
    TargetExists(String),

    /// A song folder has more than one old track-name set; we refuse to guess.
    #[error("ambiguous song '{folder}': multiple track names present: {middles:?}")]
    Ambiguous { folder: String, middles: Vec<String> },

    /// A proposed song name is not a usable folder/track name.
    #[error("invalid name '{name}': {reason}")]
    InvalidName { name: String, reason: String },

    #[error("not found: {0}")]
    NotFound(String),

    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, CoreError>;

impl CoreError {
    pub fn io(path: impl Into<String>, source: std::io::Error) -> Self {
        CoreError::Io {
            path: path.into(),
            source,
        }
    }
}
