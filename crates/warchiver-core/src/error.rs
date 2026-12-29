use std::io;

pub type Result<T> = std::result::Result<T, Error>;

/// All failure modes. Malformed input must always surface as one of these –
/// the engine never panics on archive content.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{context}: {source}")]
    Io {
        context: String,
        #[source]
        source: io::Error,
    },
    #[error("unsupported: {0}")]
    Unsupported(String),
    #[error("unsafe entry path {entry:?}: {reason}")]
    UnsafePath { entry: String, reason: &'static str },
    #[error("safety limit exceeded: {0}")]
    LimitExceeded(String),
    #[error("operation cancelled")]
    Cancelled,
    #[error("corrupt or malformed archive: {0}")]
    Corrupt(String),
    #[error("a password is required, or the password is wrong")]
    Password,
    #[error("incomplete multipart archive, missing: {0}")]
    MissingPart(String),
    #[error("invalid input: {0}")]
    InvalidInput(String),
}

impl Error {
    pub fn io(context: impl Into<String>, source: io::Error) -> Self {
        // Decoder failures arrive as io errors; classify them for the UI.
        match source.kind() {
            io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof => {
                Error::Corrupt(format!("{}: {}", context.into(), source))
            }
            _ => Error::Io { context: context.into(), source },
        }
    }
}

/// Attach context to `io::Result` without `unwrap`/`expect`.
pub trait IoContext<T> {
    fn ctx(self, what: impl FnOnce() -> String) -> Result<T>;
}
impl<T> IoContext<T> for io::Result<T> {
    fn ctx(self, what: impl FnOnce() -> String) -> Result<T> {
        self.map_err(|e| Error::io(what(), e))
    }
}

impl From<zip::result::ZipError> for Error {
    fn from(e: zip::result::ZipError) -> Self {
        use zip::result::ZipError as Z;
        match e {
            Z::Io(e) => Error::io("zip", e),
            Z::InvalidPassword => Error::Password,
            Z::UnsupportedArchive(m) if m == Z::PASSWORD_REQUIRED => Error::Password,
            Z::UnsupportedArchive(m) => Error::Unsupported(m.to_string()),
            Z::CompressionMethodNotSupported(m) => {
                Error::Unsupported(format!("zip compression method {m}"))
            }
            other => Error::Corrupt(other.to_string()),
        }
    }
}

impl From<sevenz_rust2::Error> for Error {
    fn from(e: sevenz_rust2::Error) -> Self {
        use sevenz_rust2::Error as S;
        match e {
            S::PasswordRequired | S::MaybeBadPassword(_) => Error::Password,
            S::Io(e, ctx) => Error::io(format!("7z {ctx}"), e),
            S::FileOpen(e, p) => Error::io(format!("open {p}"), e),
            S::UnsupportedCompressionMethod(m) => Error::Unsupported(format!("7z method {m}")),
            S::MaxMemLimited { max_kb, actaul_kb } => Error::LimitExceeded(format!(
                "7z needs {actaul_kb} KiB of memory, limit is {max_kb} KiB"
            )),
            other => Error::Corrupt(other.to_string()),
        }
    }
}
