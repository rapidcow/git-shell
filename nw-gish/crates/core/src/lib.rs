//! Shared pieces of nw-gish: configuration, repository paths, git
//! subprocess helpers, ref snapshots, ACL letters and identities.

pub mod acl;
pub mod config;
pub mod git;
pub mod ident;
pub mod keys;
pub mod log;
pub mod paths;
pub mod refs;
pub mod sha1;
pub mod time;
pub mod words;

use std::fmt;

/// A plain error message.  Everything in here ends up either in the log
/// or on a client's stderr, so a string is all it ever needs to be.
#[derive(Debug, Clone)]
pub struct Error(pub String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;

#[macro_export]
macro_rules! err {
    ($($t:tt)*) => { $crate::Error(format!($($t)*)) };
}

#[macro_export]
macro_rules! bail {
    ($($t:tt)*) => { return Err($crate::err!($($t)*)) };
}
