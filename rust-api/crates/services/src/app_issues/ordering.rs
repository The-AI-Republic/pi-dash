#![forbid(unsafe_code)]

//! Compatibility re-export: the ordering port now lives in the read layer
//! ([`crate::read::issue_ordering`]) so operations can import it.

pub use crate::read::issue_ordering::*;
