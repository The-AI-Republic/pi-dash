//! Cursor paginator kernel moved to `pidash_services::paginator` (UOP-89).
//! The API keeps this shim so existing callers and tests resolve unchanged.

pub use pidash_services::paginator::*;
