use thiserror::Error;

pub type AppResult<T> = Result<T, AppError>;

#[derive(Debug, Error)]
pub enum AppError {
    #[error("database operation failed: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("I/O operation failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("permission denied: {0}")]
    PermissionDenied(String),
    #[error("authentication failed")]
    AuthenticationFailed,
    #[error("configuration error: {0}")]
    Configuration(String),
    #[error("integration failed: {0}")]
    Integration(String),
    #[error("serialization failed: {0}")]
    Serialization(#[from] serde_json::Error),
    #[error("spreadsheet operation failed: {0}")]
    Spreadsheet(String),
    #[error("PDF operation failed: {0}")]
    Pdf(String),
    #[error("CSV operation failed: {0}")]
    Csv(#[from] csv::Error),
    #[error("cryptographic operation failed")]
    Crypto,
}
