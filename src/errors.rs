use thiserror::Error;

#[derive(Debug, Error)]
pub enum AppError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("polars error: {0}")]
    Polars(#[from] polars::error::PolarsError),
    #[error("xlsx error: {0}")]
    Xlsx(#[from] calamine::XlsxError),
    #[error("xlsx parse error: {0}")]
    XlsxParse(#[from] calamine::Error),
    #[error("xlsx write error: {0}")]
    XlsxWrite(#[from] rust_xlsxwriter::XlsxError),
    #[error("unsupported file format for path: {0}")]
    UnsupportedFormat(String),
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("no dataset is currently loaded")]
    NoDataset,
}

pub type AppResult<T> = Result<T, AppError>;
