//! Runner enrollment + auth + machines domain surface (D-13, stage 5).
//!
//! Ports `apps/api/pi_dash/runner/` for the services layer, bottom-up:
//!
//! * [`tokens`] — token minting + key ring + access-JWT mint (`services/tokens.py`).
//! * [`pod_naming`] — pod-name validation (`services/pod_naming.py`).
//! * [`purge`] — `purge_local` query-flag parsing
//!   (`services/runner_delete.py:146-163`, PIDASHCONV-587).
//! * [`serializers`] — output shapes + request validation
//!   (`runner/serializers.py`, PIDASHCONV-579).
//! * [`queries`] — daemon-enrollment read/write statement sets
//!   (`runner/views/enrollment.py`, PIDASHCONV-582) plus pods +
//!   projects + desktop reads (`runner/views/pods.py`,
//!   `projects.py`, `desktop.py`, PIDASHCONV-584) + machines/runners
//!   reads + revoke/rotate writes (`runner/views/runners.py`,
//!   PIDASHCONV-583).
//! * [`validation`] — run-creation validation + pod resolution
//!   (`services/validation.py:28-182`, PIDASHCONV-587).
//! * [`revoke`] — `Runner.revoke` cascade (`runner/models.py:542-685`,
//!   PIDASHCONV-588).
//! * [`delete`] — `delete_runner` + `delete_dev_machine`
//!   (`services/runner_delete.py:47-143`, PIDASHCONV-588).
//!
//! Wiring note: the crate root declares `pub mod runner_enroll;` (seam for
//! this issue's new files); sibling D-13 issues add their own files here.
//! `mod.rs` edits stay additive-only.
pub mod delete;
pub mod dispatch_rules;
pub mod fire;
pub mod machine_controls;
pub mod machine_identity;
pub mod machine_merge;
pub mod opendash_agent_naming;
pub mod pod_naming;
pub mod purge;
pub mod queries;
pub mod revoke;
pub mod serializers;
pub mod tokens;
pub mod validation;
