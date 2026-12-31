//! Typed issue operations.
//!
//! The shared update pilot starts with the typed change the frontends'
//! wire adapters build. Operations take [`change::IssueChange`], never a
//! JSON body or a wire field name.

pub mod change;
pub mod update;
pub mod validate;

pub use change::{
    Description, IssueChange, Patch, Priority, RefCheck, RefTarget, SequenceId, WireBody, WireNames,
};
