//! Re-export of the shared DRF-compatible JSON kernel (`pidash_services::serializer`).
//!
//! The kernel moved to the services crate so read loaders can share it
//! with the frontends; existing `crate::serializer` paths keep working.

pub use pidash_services::serializer::*;
