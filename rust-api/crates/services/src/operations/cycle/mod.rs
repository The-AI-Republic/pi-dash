//! Typed cycle operations.
//!
//! The archive and unarchive operations share the row loader, the
//! transactional writer and the authorization table; the frontends keep
//! their own wire shapes and status codes.

pub mod archive;
pub mod delete;
pub mod remove_issue;
pub mod unarchive;

#[cfg(test)]
pub(crate) mod test_support;
