use std::fmt;
use std::path::PathBuf;

/// Errors of the hardware layer.
#[derive(Debug)]
pub enum Error {
    /// No device with this name (UIO, IIO).
    NotFound(String),
    /// The core is locked by another process.
    Busy(String),
    /// A file operation failed.
    Io { path: PathBuf, err: std::io::Error },
    /// The ID register does not hold the expected value.
    BadId { core: &'static str, got: u32, want: u32 },
    /// Bad argument or unexpected device state.
    Invalid(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NotFound(s) => write!(f, "{s}"),
            Error::Busy(s) => write!(f, "{s}"),
            Error::Io { path, err } => write!(f, "{}: {err}", path.display()),
            Error::BadId { core, got, want } => {
                write!(f, "{core} core not found (ID {got:08x}, expected {want:08x})")
            }
            Error::Invalid(s) => write!(f, "{s}"),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

pub(crate) fn io_err(path: impl Into<PathBuf>) -> impl FnOnce(std::io::Error) -> Error {
    let path = path.into();
    move |err| Error::Io { path, err }
}
