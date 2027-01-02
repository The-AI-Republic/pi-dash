//! Typed module operations.
//!
//! The archive, unarchive, delete and remove-issue operations share the
//! row loader, the transactional writers and the authorization table; the
//! frontends keep their own wire shapes and status codes.

pub mod archive;
pub mod delete;
pub mod list;
pub mod remove_issue;
pub mod unarchive;

#[cfg(test)]
mod test_support;
