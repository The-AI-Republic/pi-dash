//! Public operation services.
//!
//! Today's operation modules live unchanged under [`legacy`] until their
//! callers move onto the typed operations. The re-exports below keep the
//! existing `operations::*` paths and every SDK path unchanged.

pub mod actor;
pub mod authz;
pub mod cycle;
pub mod deps;
pub mod error;
pub mod fields;
pub mod issue;
pub mod legacy;
pub mod module;
pub mod scheduler;

pub use legacy::comments;
pub use legacy::deps::Deps;
pub use legacy::error::{Error, Outcome};
pub use legacy::issues;
pub use legacy::pull_requests;
pub use legacy::relations;
pub use legacy::workpad;
pub use legacy::{requested_data_text, requested_data_value};

use chrono::{DateTime, Timelike, Utc};

/// `timezone.now()` at microsecond precision: Python datetimes carry
/// microseconds and Postgres `timestamptz` stores them, so responses and
/// rows use the same truncated value.
pub(crate) fn now_micros() -> DateTime<Utc> {
    let now = Utc::now();
    now.with_nanosecond(now.nanosecond() / 1000 * 1000)
        .unwrap_or(now)
}
