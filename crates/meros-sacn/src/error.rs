// SPDX-License-Identifier: AGPL-3.0-only
//! Errors.

use core::fmt;

/// Why a packet could not be read, or a socket could not be used.
#[derive(Debug)]
pub enum SacnError {
    /// The datagram is not an E1.31 packet at all.
    NotE131,
    /// The packet ended before a field it declared.
    Truncated,
    /// A field held something the standard does not allow.
    Malformed {
        /// Which field.
        what: &'static str,
        /// What was wrong with it.
        why: String,
    },
    /// A socket operation failed.
    Io {
        /// What went wrong.
        why: String,
    },
    /// A universe outside the legal range.
    BadUniverse(u16),
}

impl fmt::Display for SacnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotE131 => write!(
                f,
                "not an E1.31 packet: the ACN packet identifier does not match"
            ),
            Self::Truncated => write!(f, "the packet ended before a field it declared"),
            Self::Malformed { what, why } => write!(f, "malformed {what}: {why}"),
            Self::Io { why } => write!(f, "socket error: {why}"),
            Self::BadUniverse(u) => write!(
                f,
                "universe {u} is outside the legal range 1..=63999 (0 and 64000+ are reserved)"
            ),
        }
    }
}

impl std::error::Error for SacnError {}

impl From<std::io::Error> for SacnError {
    fn from(e: std::io::Error) -> Self {
        Self::Io { why: e.to_string() }
    }
}

/// Result alias for this crate.
pub type Result<T> = core::result::Result<T, SacnError>;
