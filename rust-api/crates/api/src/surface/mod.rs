//! Frontend request-surface adapters shared by the handlers.
//!
//! Each frontend has one request-surface module with the pieces every
//! handler must not re-implement:
//!
//! * one extractor turning the request's credential (and run header) into
//!   the shared [`Actor`](pidash_services::operations::actor::Actor),
//! * one renderer from [`OpError`](pidash_services::operations::error::OpError)
//!   to that frontend's status codes and wire bodies,
//! * and, where the frontend needs it, one request-body entry.
//!
//! These modules are foundation only during I-04: no handler uses them
//! yet. Handlers move onto them as their actions move onto typed
//! operations.

pub mod v1;
pub mod web;
