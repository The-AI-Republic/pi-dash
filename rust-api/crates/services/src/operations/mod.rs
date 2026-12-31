//! Public operation services.
//!
//! Today's operation modules live unchanged under [`legacy`] until their
//! callers move onto the typed operations. The re-exports below keep the
//! existing `operations::*` paths and every SDK path unchanged.

pub mod actor;
pub mod authz;
pub mod deps;
pub mod error;
pub mod fields;
pub mod issue;
pub mod legacy;

pub use legacy::comments;
pub use legacy::deps::Deps;
pub use legacy::error::{Error, Outcome};
pub use legacy::issues;
pub use legacy::pull_requests;
pub use legacy::relations;
pub use legacy::workpad;
pub use legacy::{requested_data_text, requested_data_value};
