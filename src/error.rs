//! One typed error for the whole crate. Causes stay attached as `source()`.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub enum QuotumError {
    Io { path: PathBuf, source: io::Error },
    UnsafePath { path: PathBuf, reason: &'static str },
    HttpTransport(Box<ureq::Error>),
    HttpStatus(u16),
    RedirectBlocked,
    BodyTooLarge,
    InvalidUrl(&'static str),
    Schema(&'static str),
    Json(serde_json::Error),
    Credentials(&'static str),
    Crypto,
    Config(&'static str),
    Command(&'static str),
}

pub type Result<T> = std::result::Result<T, QuotumError>;

impl QuotumError {
    pub(crate) fn io_at(path: &Path, source: io::Error) -> Self {
        Self::Io {
            path: path.to_path_buf(),
            source,
        }
    }

    /// True for failures worth retrying soon (network or a dead child),
    /// false for rejections that only a person can fix.
    pub(crate) fn is_transport(&self) -> bool {
        matches!(
            self,
            Self::HttpTransport(_) | Self::Command(_) | Self::HttpStatus(500..=599)
        )
    }
}

impl fmt::Display for QuotumError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, .. } => write!(f, "I/O error at {}", path.display()),
            Self::UnsafePath { path, reason } => {
                write!(f, "refused unsafe path {}: {reason}", path.display())
            }
            Self::HttpTransport(_) => f.write_str("network request failed"),
            Self::HttpStatus(code) => write!(f, "server answered HTTP {code}"),
            Self::RedirectBlocked => f.write_str("redirect refused"),
            Self::BodyTooLarge => f.write_str("response too large"),
            Self::InvalidUrl(why) => write!(f, "invalid URL: {why}"),
            Self::Schema(why) => write!(f, "unexpected response shape: {why}"),
            Self::Json(_) => f.write_str("invalid JSON"),
            Self::Credentials(why) => write!(f, "credentials: {why}"),
            Self::Crypto => f.write_str("decryption failed"),
            Self::Config(why) => write!(f, "config: {why}"),
            Self::Command(why) => write!(f, "command: {why}"),
        }
    }
}

impl std::error::Error for QuotumError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::HttpTransport(err) => Some(err.as_ref()),
            Self::Json(err) => Some(err),
            _ => None,
        }
    }
}

impl From<serde_json::Error> for QuotumError {
    fn from(err: serde_json::Error) -> Self {
        Self::Json(err)
    }
}
