//! Hardware-fingerprint dev-machine identity and shared resolution
//! (OPENDASH-516, design `built_engine_as_runner` §4.10).
//!
//! One shared resolution rule ([`resolve_dev_machine`]) backs every path
//! that finds or creates a `dev_machine` record (sign-in machine-token
//! exchange, runner create, legacy runner enroll, desktop enroll), and
//! [`claim_fingerprint`] backs machine-session open so existing installs
//! report their hash after an upgrade without signing in again.
//!
//! Safety invariants:
//! - Match strictly within one `owner_id`. A foreign `dev_machine_id` is
//!   never revealed or mutated: with a fingerprint it is ignored and
//!   resolved for the caller; without a fingerprint it stays `Ownership`
//!   (404 `dev_machine_not_found`).
//! - Cloned virtual machines can share an OS machine ID. Never merge two
//!   records when another record holding the same hash has a live session
//!   ([`machine_merge::has_live_session`]). Instead, the second machine
//!   keeps its own record *without* the hash (`fingerprint = ""`) and is
//!   found by its random `dev_machine_id`, so neither keeps taking over
//!   the other's record.
//! - Never merge on hostname alone.
//! - Older clients sending no fingerprint keep working.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use opendash_db::entity::{dev_machine, runner as runner_entity};
use opendash_db::orm_tx::{is_integrity_violation, TxConn};
use sea_orm::sea_query::Expr;
use sea_orm::{
    ColumnTrait, ConnectionTrait, DbErr, EntityTrait, QueryFilter, QueryOrder, QuerySelect, Set,
};
use serde_json::Value;
use sqlx::{Connection as _, Postgres, Transaction};
use uuid::Uuid;

use crate::runner_enroll::machine_merge::{self, MergeError, MergeOutcome};
use crate::runner_enroll::queries::enroll_reads;

/// Exact length of a lowercase hex SHA-256 fingerprint.
pub const FINGERPRINT_LEN: usize = 64;

/// Malformed `machine_fingerprint` in a request body -> HTTP 400
/// `{"error": "invalid_machine_fingerprint"}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("invalid_machine_fingerprint")]
pub struct InvalidMachineFingerprint;

/// Validate an optional string fingerprint: absent / empty / whitespace-only
/// becomes `""`, otherwise must be 64 lowercase ASCII hex digits.
pub fn parse_machine_fingerprint(raw: Option<&str>) -> Result<String, InvalidMachineFingerprint> {
    let Some(raw) = raw else {
        return Ok(String::new());
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed.len() != FINGERPRINT_LEN
        || !trimmed
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(InvalidMachineFingerprint);
    }
    Ok(trimmed.to_owned())
}

/// Validate a JSON value for `machine_fingerprint`: `None` / `Null` / `""`
/// becomes `""`; any non-string or non-hex string fails with
/// [`InvalidMachineFingerprint`].
pub fn parse_machine_fingerprint_json(
    raw: Option<&Value>,
) -> Result<String, InvalidMachineFingerprint> {
    match raw {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(s)) => parse_machine_fingerprint(Some(s)),
        Some(_) => Err(InvalidMachineFingerprint),
    }
}

/// Follow `merged_into_id` links (cycle-protected) to the final survivor
/// id when `dev_machine_id` names a merged record; `None` if the row does
/// not exist or was never merged.
pub async fn merged_survivor_id(
    db: &impl ConnectionTrait,
    dev_machine_id: Uuid,
) -> Result<Option<Uuid>, DbErr> {
    let Some(first) = dev_machine::Entity::find_by_id(dev_machine_id)
        .one(db)
        .await?
    else {
        return Ok(None);
    };
    let Some(mut next_id) = first.merged_into_id else {
        return Ok(None);
    };
    let mut seen = HashSet::new();
    seen.insert(first.id);
    let mut current = first.id;
    while seen.insert(next_id) {
        current = next_id;
        let Some(row) = dev_machine::Entity::find_by_id(current).one(db).await? else {
            break;
        };
        match row.merged_into_id {
            Some(nxt) => next_id = nxt,
            None => break,
        }
    }
    Ok(Some(current))
}

fn is_active(machine: &dev_machine::Model) -> bool {
    machine.revoked_at.is_none() && machine.merged_into_id.is_none()
}

/// Inputs for [`resolve_dev_machine`].
pub struct ResolveMachineInput<'a> {
    pub user_id: Uuid,
    pub dev_machine_id: Option<Uuid>,
    pub host_label: &'a str,
    /// Validated fingerprint (`""` when absent, else 64 lowercase hex chars).
    pub fingerprint: &'a str,
    /// Optional provisioning tag (`None` defaults to `"manual"` on create
    /// and leaves the legacy host-label fallback unfiltered).
    pub provisioning: Option<&'a str>,
    /// System actor user id for any automatic merge comments.
    pub actor_id: Uuid,
    pub now: DateTime<Utc>,
}

/// Result of [`resolve_dev_machine`].
#[derive(Debug, Clone)]
pub struct ResolvedMachine {
    pub machine: dev_machine::Model,
    /// Post-commit effects from any automatic merge performed inside the
    /// transaction. The caller must fire them after committing.
    pub merge_outcomes: Vec<MergeOutcome>,
}

/// Failure from [`resolve_dev_machine`].
#[derive(Debug, thiserror::Error)]
pub enum ResolveError {
    /// `dev_machine_id` belongs to another user and no fingerprint was
    /// supplied (404 `dev_machine_not_found`).
    #[error("dev_machine_not_found")]
    Ownership,
    /// Database / merge storage failure (500).
    #[error("dev machine resolve db error: {0}")]
    Db(String),
}

impl From<DbErr> for ResolveError {
    fn from(err: DbErr) -> Self {
        Self::Db(err.to_string())
    }
}

impl From<sqlx::Error> for ResolveError {
    fn from(err: sqlx::Error) -> Self {
        Self::Db(err.to_string())
    }
}

/// Resolve (or create, or merge) the one active `dev_machine` record for
/// this computer inside the caller's transaction.
///
/// Retries once on a concurrent unique violation (`23505` on `(owner_id,
/// fingerprint)` or `id`) using a savepoint so two simultaneous first
/// sign-ins converge cleanly onto one record without erroring.
pub async fn resolve_dev_machine(
    tx: &mut Transaction<'_, Postgres>,
    input: &ResolveMachineInput<'_>,
) -> Result<Option<ResolvedMachine>, ResolveError> {
    let max_attempts = 3u8;
    for attempt in 0..max_attempts {
        match resolve_once(tx, input).await {
            Ok(Some(resolved)) => return Ok(Some(resolved)),
            Ok(None) => return Ok(None),
            Err(ResolveAttemptError::UniqueCollision) if attempt + 1 < max_attempts => continue,
            Err(ResolveAttemptError::UniqueCollision) => {
                return Err(ResolveError::Db(
                    "concurrent dev_machine unique collision after retries".to_owned(),
                ));
            }
            Err(ResolveAttemptError::Fatal(err)) => return Err(err),
        }
    }
    unreachable!("loop always returns")
}

enum ResolveAttemptError {
    UniqueCollision,
    Fatal(ResolveError),
}

impl From<DbErr> for ResolveAttemptError {
    fn from(err: DbErr) -> Self {
        Self::Fatal(ResolveError::from(err))
    }
}

impl From<sqlx::Error> for ResolveAttemptError {
    fn from(err: sqlx::Error) -> Self {
        Self::Fatal(ResolveError::from(err))
    }
}

/// Lock a set of machine ids in deterministic ascending UUID order so
/// concurrent merges/claims never deadlock.
async fn lock_machines_ordered(
    db: &impl ConnectionTrait,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, dev_machine::Model>, DbErr> {
    let mut sorted: Vec<Uuid> = ids.to_vec();
    sorted.sort();
    sorted.dedup();
    let mut map = HashMap::with_capacity(sorted.len());
    for id in sorted {
        if let Some(row) = dev_machine::Entity::find_by_id(id)
            .lock_exclusive()
            .one(db)
            .await?
        {
            map.insert(id, row);
        }
    }
    Ok(map)
}

async fn follow_merged_unlocked(
    db: &impl ConnectionTrait,
    mut machine: dev_machine::Model,
) -> Result<dev_machine::Model, DbErr> {
    let mut seen = HashSet::new();
    seen.insert(machine.id);
    while let Some(target_id) = machine.merged_into_id {
        if !seen.insert(target_id) {
            break;
        }
        let Some(next) = dev_machine::Entity::find_by_id(target_id).one(db).await? else {
            break;
        };
        machine = next;
    }
    Ok(machine)
}

async fn touch_machine(
    db: &impl ConnectionTrait,
    machine: &dev_machine::Model,
    host_label: &str,
    now: DateTime<Utc>,
) -> Result<dev_machine::Model, DbErr> {
    let selection = enroll_reads::touch_selection(host_label, &machine.host_label, &machine.label);
    let normalized = enroll_reads::normalize_host_label(host_label);
    let label = enroll_reads::dev_machine_label(&normalized);
    enroll_reads::touch_dev_machine(
        db,
        machine.id,
        selection.update_host_label.then_some(normalized.as_str()),
        selection.update_label.then_some(label.as_str()),
        now,
    )
    .await?;
    let mut updated = machine.clone();
    updated.last_seen_at = Some(now.into());
    updated.updated_at = now.into();
    if selection.update_host_label {
        updated.host_label = normalized;
    }
    if selection.update_label {
        updated.label = label;
    }
    Ok(updated)
}

async fn stamp_fingerprint_in_savepoint(
    tx: &mut Transaction<'_, Postgres>,
    machine_id: Uuid,
    fingerprint: &str,
    now: DateTime<Utc>,
) -> Result<(), ResolveAttemptError> {
    let mut savepoint = (**tx).begin().await?;
    let res = {
        let conn = TxConn::new(&mut savepoint);
        dev_machine::Entity::update_many()
            .col_expr(
                dev_machine::Column::Fingerprint,
                Expr::value(fingerprint.to_owned()),
            )
            .col_expr(dev_machine::Column::UpdatedAt, Expr::value(now))
            .filter(dev_machine::Column::Id.eq(machine_id))
            .exec(&conn)
            .await
    };
    match res {
        Ok(_) => {
            savepoint.commit().await?;
            Ok(())
        }
        Err(err) if is_integrity_violation(&err) => {
            savepoint.rollback().await?;
            Err(ResolveAttemptError::UniqueCollision)
        }
        Err(err) => {
            let _ = savepoint.rollback().await;
            Err(ResolveAttemptError::Fatal(ResolveError::from(err)))
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn insert_machine_in_savepoint(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    owner_id: Uuid,
    host_label: &str,
    fingerprint: &str,
    provisioning: &str,
    now: DateTime<Utc>,
) -> Result<dev_machine::Model, ResolveAttemptError> {
    let label = enroll_reads::dev_machine_label(host_label);
    let model = dev_machine::ActiveModel {
        id: Set(id),
        owner_id: Set(owner_id),
        host_label: Set(host_label.to_owned()),
        label: Set(label.clone()),
        visibility: Set(0),
        provisioning: Set(provisioning.to_owned()),
        engine_paused_by_owner: Set(false),
        engine_auto_pause_reason: Set(String::new()),
        engine_team_runs: Set(false),
        engine_sign_in_state: Set("never".to_owned()),
        engine_credential_expires_at: Set(None),
        engine_state: Set(serde_json::json!({})),
        engine_state_reported_at: Set(None),
        merged_into_id: Set(None),
        merge_result: Set(serde_json::json!({})),
        fingerprint: Set(fingerprint.to_owned()),
        last_seen_at: Set(Some(now.into())),
        revoked_at: Set(None),
        created_at: Set(now.into()),
        updated_at: Set(now.into()),
    };
    let mut savepoint = (**tx).begin().await?;
    let res = {
        let conn = TxConn::new(&mut savepoint);
        dev_machine::Entity::insert(model)
            .exec_without_returning(&conn)
            .await
    };
    match res {
        Ok(_) => {
            savepoint.commit().await?;
            Ok(dev_machine::Model {
                id,
                owner_id,
                host_label: host_label.to_owned(),
                label,
                visibility: 0,
                provisioning: provisioning.to_owned(),
                engine_paused_by_owner: false,
                engine_auto_pause_reason: String::new(),
                engine_team_runs: false,
                engine_sign_in_state: "never".to_owned(),
                engine_credential_expires_at: None,
                engine_state: serde_json::json!({}),
                engine_state_reported_at: None,
                merged_into_id: None,
                merge_result: serde_json::json!({}),
                fingerprint: fingerprint.to_owned(),
                last_seen_at: Some(now.into()),
                revoked_at: None,
                created_at: now.into(),
                updated_at: now.into(),
            })
        }
        Err(err) if is_integrity_violation(&err) => {
            savepoint.rollback().await?;
            Err(ResolveAttemptError::UniqueCollision)
        }
        Err(err) => {
            let _ = savepoint.rollback().await;
            Err(ResolveAttemptError::Fatal(ResolveError::from(err)))
        }
    }
}

/// Pick the surviving machine among fingerprint candidates: most
/// non-revoked runners, breaking ties by oldest `created_at` then id.
async fn pick_survivor(
    db: &impl ConnectionTrait,
    machines: &[dev_machine::Model],
) -> Result<dev_machine::Model, DbErr> {
    if machines.len() == 1 {
        return Ok(machines[0].clone());
    }
    let ids: Vec<Uuid> = machines.iter().map(|m| m.id).collect();
    let runner_machine_ids: Vec<Option<Uuid>> = runner_entity::Entity::find()
        .select_only()
        .column(runner_entity::Column::DevMachineId)
        .filter(runner_entity::Column::DevMachineId.is_in(ids))
        .filter(runner_entity::Column::RevokedAt.is_null())
        .into_tuple()
        .all(db)
        .await?;
    let mut counts: HashMap<Uuid, usize> = HashMap::new();
    for mid in runner_machine_ids.into_iter().flatten() {
        *counts.entry(mid).or_insert(0) += 1;
    }
    let mut ordered = machines.to_vec();
    ordered.sort_by(|a, b| {
        let ca = counts.get(&a.id).copied().unwrap_or(0);
        let cb = counts.get(&b.id).copied().unwrap_or(0);
        cb.cmp(&ca)
            .then_with(|| a.created_at.cmp(&b.created_at))
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(ordered.into_iter().next().expect("non-empty machines"))
}

async fn any_has_live_session(
    db: &impl ConnectionTrait,
    machines: &[dev_machine::Model],
    now: DateTime<Utc>,
) -> Result<bool, DbErr> {
    for m in machines {
        if machine_merge::has_live_session(db, m.id, now).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn merge_others_into(
    db: &impl ConnectionTrait,
    user_id: Uuid,
    survivor_id: Uuid,
    others: &[dev_machine::Model],
    actor_id: Uuid,
    now: DateTime<Utc>,
) -> Result<Vec<MergeOutcome>, ResolveAttemptError> {
    let mut outcomes = Vec::new();
    for other in others {
        if other.id == survivor_id || !is_active(other) {
            continue;
        }
        match machine_merge::merge_dev_machine(db, user_id, other.id, survivor_id, actor_id, now)
            .await
        {
            Ok(outcome) => outcomes.push(outcome),
            Err(MergeError::LiveSession) => {
                // Defensive: a session opened right after our liveness check.
                // Never merge a live machine; skip it and keep going.
                tracing::info!(
                    source = %other.id,
                    target = %survivor_id,
                    "dev_machine.auto_merge_skipped_live_session"
                );
            }
            Err(err) => {
                return Err(ResolveAttemptError::Fatal(ResolveError::Db(
                    err.to_string(),
                )));
            }
        }
    }
    Ok(outcomes)
}

async fn resolve_once(
    tx: &mut Transaction<'_, Postgres>,
    input: &ResolveMachineInput<'_>,
) -> Result<Option<ResolvedMachine>, ResolveAttemptError> {
    let host_label = enroll_reads::normalize_host_label(input.host_label);
    let fingerprint = input.fingerprint;
    let provisioning_default = input.provisioning.unwrap_or("manual");

    if input.dev_machine_id.is_none() && host_label.is_empty() && fingerprint.is_empty() {
        return Ok(None);
    }

    // 1. Probe candidate ids (unlocked first) so we can lock every involved
    //    row in deterministic ascending UUID order (zero deadlock risk).
    let mut id_taken = false;
    let mut by_id_probe: Option<Uuid> = None;
    let mut fp_probe_ids: Vec<Uuid> = Vec::new();

    {
        let conn = TxConn::new(&mut *tx);
        if let Some(req_id) = input.dev_machine_id {
            if let Some(found) = dev_machine::Entity::find_by_id(req_id).one(&conn).await? {
                id_taken = true;
                if found.owner_id != input.user_id {
                    if fingerprint.is_empty() {
                        return Err(ResolveAttemptError::Fatal(ResolveError::Ownership));
                    }
                    tracing::info!(
                        user = %input.user_id,
                        dev_machine = %req_id,
                        "dev_machine.foreign_id_ignored; resolving by fingerprint"
                    );
                } else {
                    let followed = follow_merged_unlocked(&conn, found).await?;
                    if followed.owner_id != input.user_id {
                        if fingerprint.is_empty() {
                            return Err(ResolveAttemptError::Fatal(ResolveError::Ownership));
                        }
                    } else {
                        by_id_probe = Some(followed.id);
                    }
                }
            }
        }
        if !fingerprint.is_empty() {
            fp_probe_ids = dev_machine::Entity::find()
                .select_only()
                .column(dev_machine::Column::Id)
                .filter(dev_machine::Column::OwnerId.eq(input.user_id))
                .filter(dev_machine::Column::Fingerprint.eq(fingerprint))
                .filter(dev_machine::Column::RevokedAt.is_null())
                .filter(dev_machine::Column::MergedIntoId.is_null())
                .order_by_asc(dev_machine::Column::CreatedAt)
                .order_by_asc(dev_machine::Column::Id)
                .into_tuple()
                .all(&conn)
                .await?;
        }
    }

    // Lock every probed row in ascending UUID order.
    let mut to_lock = fp_probe_ids.clone();
    if let Some(id) = by_id_probe {
        to_lock.push(id);
    }
    let locked = if to_lock.is_empty() {
        HashMap::new()
    } else {
        let conn = TxConn::new(&mut *tx);
        lock_machines_ordered(&conn, &to_lock).await?
    };

    // Re-check `by_id` under lock (it could have been merged concurrently
    // between our unlocked probe and acquiring the lock).
    let by_id: Option<dev_machine::Model> = if let Some(id) = by_id_probe {
        match locked.get(&id) {
            Some(m) if m.merged_into_id.is_some() => {
                // Concurrent merge landed; retry to follow the new survivor.
                return Err(ResolveAttemptError::UniqueCollision);
            }
            Some(m) => Some(m.clone()),
            None => None,
        }
    } else {
        None
    };

    let fp_candidates: Vec<dev_machine::Model> = fp_probe_ids
        .iter()
        .filter_map(|id| locked.get(id))
        .filter(|m| is_active(m) && m.fingerprint == fingerprint)
        .cloned()
        .collect();

    // -----------------------------------------------------------------------
    // Case A: No fingerprint sent (older CLI or container with no usable ID)
    // -----------------------------------------------------------------------
    if fingerprint.is_empty() {
        if let Some(m) = by_id {
            let conn = TxConn::new(&mut *tx);
            let touched = touch_machine(&conn, &m, &host_label, input.now).await?;
            return Ok(Some(ResolvedMachine {
                machine: touched,
                merge_outcomes: Vec::new(),
            }));
        }
        if input.dev_machine_id.is_none() && !host_label.is_empty() {
            let existing = {
                let conn = TxConn::new(&mut *tx);
                let mut query = dev_machine::Entity::find()
                    .filter(dev_machine::Column::OwnerId.eq(input.user_id))
                    .filter(dev_machine::Column::HostLabel.eq(&host_label))
                    .filter(dev_machine::Column::RevokedAt.is_null())
                    .filter(dev_machine::Column::MergedIntoId.is_null());
                if let Some(prov) = input.provisioning {
                    query = query.filter(dev_machine::Column::Provisioning.eq(prov));
                }
                query
                    .order_by_asc(dev_machine::Column::CreatedAt)
                    .order_by_asc(dev_machine::Column::Id)
                    .lock_exclusive()
                    .one(&conn)
                    .await?
            };
            if let Some(existing) = existing {
                let conn = TxConn::new(&mut *tx);
                let touched = touch_machine(&conn, &existing, &host_label, input.now).await?;
                return Ok(Some(ResolvedMachine {
                    machine: touched,
                    merge_outcomes: Vec::new(),
                }));
            }
        }
        let new_id = match input.dev_machine_id {
            Some(id) if !id_taken => id,
            _ => Uuid::new_v4(),
        };
        let created = insert_machine_in_savepoint(
            tx,
            new_id,
            input.user_id,
            &host_label,
            "",
            provisioning_default,
            input.now,
        )
        .await?;
        return Ok(Some(ResolvedMachine {
            machine: created,
            merge_outcomes: Vec::new(),
        }));
    }

    // -----------------------------------------------------------------------
    // Case B: Fingerprint present AND `by_id` is an active record of `user_id`
    // -----------------------------------------------------------------------
    if let Some(m) = by_id.as_ref().filter(|m| is_active(m)) {
        if m.fingerprint == fingerprint {
            // Already stamped with this exact hash.
            let others: Vec<dev_machine::Model> = fp_candidates
                .iter()
                .filter(|c| c.id != m.id)
                .cloned()
                .collect();
            let mut merge_outcomes = Vec::new();
            if !others.is_empty() {
                let conn = TxConn::new(&mut *tx);
                if !any_has_live_session(&conn, &others, input.now).await? {
                    merge_outcomes = merge_others_into(
                        &conn,
                        input.user_id,
                        m.id,
                        &others,
                        input.actor_id,
                        input.now,
                    )
                    .await?;
                }
            }
            let conn = TxConn::new(&mut *tx);
            let touched = touch_machine(&conn, m, &host_label, input.now).await?;
            return Ok(Some(ResolvedMachine {
                machine: touched,
                merge_outcomes,
            }));
        }

        if m.fingerprint.is_empty() {
            let others: Vec<dev_machine::Model> = fp_candidates
                .iter()
                .filter(|c| c.id != m.id)
                .cloned()
                .collect();
            if !others.is_empty() {
                let other_is_live = {
                    let conn = TxConn::new(&mut *tx);
                    any_has_live_session(&conn, &others, input.now).await?
                };
                if other_is_live {
                    // Cloned VM safety: another record with this hash is
                    // currently connected. Keep `m` separate, without the
                    // hash, so both machines keep working on their own ids.
                    tracing::info!(
                        owner = %input.user_id,
                        dev_machine = %m.id,
                        "dev_machine.cloned_hash_live_peer; keeping record separate without hash"
                    );
                    let conn = TxConn::new(&mut *tx);
                    let touched = touch_machine(&conn, m, &host_label, input.now).await?;
                    return Ok(Some(ResolvedMachine {
                        machine: touched,
                        merge_outcomes: Vec::new(),
                    }));
                }
                // Offline duplicates of this computer: merge them into `m`,
                // then stamp the hash onto `m`.
                let merge_outcomes = {
                    let conn = TxConn::new(&mut *tx);
                    merge_others_into(
                        &conn,
                        input.user_id,
                        m.id,
                        &others,
                        input.actor_id,
                        input.now,
                    )
                    .await?
                };
                stamp_fingerprint_in_savepoint(tx, m.id, fingerprint, input.now).await?;
                let mut updated = m.clone();
                updated.fingerprint = fingerprint.to_owned();
                let conn = TxConn::new(&mut *tx);
                let touched = touch_machine(&conn, &updated, &host_label, input.now).await?;
                return Ok(Some(ResolvedMachine {
                    machine: touched,
                    merge_outcomes,
                }));
            }
            // No record has the hash, and `by_id` has none: stamp it.
            stamp_fingerprint_in_savepoint(tx, m.id, fingerprint, input.now).await?;
            let mut updated = m.clone();
            updated.fingerprint = fingerprint.to_owned();
            let conn = TxConn::new(&mut *tx);
            let touched = touch_machine(&conn, &updated, &host_label, input.now).await?;
            return Ok(Some(ResolvedMachine {
                machine: touched,
                merge_outcomes: Vec::new(),
            }));
        }

        // Two different non-empty fingerprints: copied config.toml from
        // another computer. Leave `m` untouched and resolve by fingerprint.
        tracing::info!(
            owner = %input.user_id,
            dev_machine = %m.id,
            "dev_machine.fingerprint_mismatch; treating as copied config"
        );
    }

    // -----------------------------------------------------------------------
    // Case C: Fingerprint present, no usable `by_id` match
    // -----------------------------------------------------------------------
    if !fp_candidates.is_empty() {
        let candidate_is_live = {
            let conn = TxConn::new(&mut *tx);
            any_has_live_session(&conn, &fp_candidates, input.now).await?
        };
        if candidate_is_live {
            // Cloned VM safety: a machine with this hash is connected right
            // now. Create a separate record WITHOUT the hash so this second
            // machine stays separate and does not hijack the live machine.
            let new_id = match input.dev_machine_id {
                Some(id) if !id_taken => id,
                _ => Uuid::new_v4(),
            };
            tracing::info!(
                owner = %input.user_id,
                new_dev_machine = %new_id,
                "dev_machine.cloned_hash_live_peer_on_create; creating separate record without hash"
            );
            let created = insert_machine_in_savepoint(
                tx,
                new_id,
                input.user_id,
                &host_label,
                "",
                provisioning_default,
                input.now,
            )
            .await?;
            return Ok(Some(ResolvedMachine {
                machine: created,
                merge_outcomes: Vec::new(),
            }));
        }

        let survivor = {
            let conn = TxConn::new(&mut *tx);
            pick_survivor(&conn, &fp_candidates).await?
        };
        let others: Vec<dev_machine::Model> = fp_candidates
            .iter()
            .filter(|c| c.id != survivor.id)
            .cloned()
            .collect();
        let merge_outcomes = if !others.is_empty() {
            let conn = TxConn::new(&mut *tx);
            merge_others_into(
                &conn,
                input.user_id,
                survivor.id,
                &others,
                input.actor_id,
                input.now,
            )
            .await?
        } else {
            Vec::new()
        };
        let conn = TxConn::new(&mut *tx);
        let touched = touch_machine(&conn, &survivor, &host_label, input.now).await?;
        return Ok(Some(ResolvedMachine {
            machine: touched,
            merge_outcomes,
        }));
    }

    // Nothing matches: create a new record holding this fingerprint.
    let new_id = match input.dev_machine_id {
        Some(id) if !id_taken => id,
        _ => Uuid::new_v4(),
    };
    let created = insert_machine_in_savepoint(
        tx,
        new_id,
        input.user_id,
        &host_label,
        fingerprint,
        provisioning_default,
        input.now,
    )
    .await?;
    Ok(Some(ResolvedMachine {
        machine: created,
        merge_outcomes: Vec::new(),
    }))
}

/// Result of [`claim_fingerprint`] on machine-session open.
#[derive(Debug, Clone)]
pub enum ClaimFingerprintOutcome {
    /// Proceed opening the session on `machine` (with any post-commit
    /// effects from merging offline duplicates into it).
    Proceed {
        machine: Box<dev_machine::Model>,
        merge_outcomes: Vec<MergeOutcome>,
    },
    /// This machine record was merged into `survivor_id`; answer HTTP 409
    /// `{"error": "dev_machine_merged", "dev_machine_id": "<survivor>"}`.
    Merged { survivor_id: Uuid },
}

/// Session-open variant of the shared identity rule: stamps `fingerprint`
/// onto `machine_id` if empty and merges any offline duplicates of the same
/// owner holding `fingerprint` into it.
///
/// Safety:
/// - If another record with `fingerprint` has a live session, leave
///   `machine_id` without the hash and do not merge (cloned VM safety).
/// - If `machine_id` already has a *different* non-empty fingerprint, leave
///   it alone (copied config).
/// - If `machine_id` was already merged, return `Merged { survivor_id }`.
pub async fn claim_fingerprint(
    tx: &mut Transaction<'_, Postgres>,
    machine_id: Uuid,
    fingerprint: &str,
    actor_id: Uuid,
    now: DateTime<Utc>,
) -> Result<ClaimFingerprintOutcome, ResolveError> {
    let max_attempts = 3u8;
    for attempt in 0..max_attempts {
        match claim_once(tx, machine_id, fingerprint, actor_id, now).await {
            Ok(outcome) => return Ok(outcome),
            Err(ResolveAttemptError::UniqueCollision) if attempt + 1 < max_attempts => continue,
            Err(ResolveAttemptError::UniqueCollision) => {
                return Err(ResolveError::Db(
                    "concurrent claim_fingerprint unique collision after retries".to_owned(),
                ));
            }
            Err(ResolveAttemptError::Fatal(err)) => return Err(err),
        }
    }
    unreachable!("loop always returns")
}

async fn claim_once(
    tx: &mut Transaction<'_, Postgres>,
    machine_id: Uuid,
    fingerprint: &str,
    actor_id: Uuid,
    now: DateTime<Utc>,
) -> Result<ClaimFingerprintOutcome, ResolveAttemptError> {
    let (owner_id, fp_probe_ids) = {
        let conn = TxConn::new(&mut *tx);
        let Some(probe) = dev_machine::Entity::find_by_id(machine_id)
            .one(&conn)
            .await?
        else {
            return Err(ResolveAttemptError::Fatal(ResolveError::Ownership));
        };
        if probe.merged_into_id.is_some() {
            let survivor = follow_merged_unlocked(&conn, probe).await?;
            return Ok(ClaimFingerprintOutcome::Merged {
                survivor_id: survivor.id,
            });
        }
        let fp_ids: Vec<Uuid> = if fingerprint.is_empty() {
            Vec::new()
        } else {
            dev_machine::Entity::find()
                .select_only()
                .column(dev_machine::Column::Id)
                .filter(dev_machine::Column::OwnerId.eq(probe.owner_id))
                .filter(dev_machine::Column::Fingerprint.eq(fingerprint))
                .filter(dev_machine::Column::RevokedAt.is_null())
                .filter(dev_machine::Column::MergedIntoId.is_null())
                .order_by_asc(dev_machine::Column::CreatedAt)
                .order_by_asc(dev_machine::Column::Id)
                .into_tuple()
                .all(&conn)
                .await?
        };
        (probe.owner_id, fp_ids)
    };

    let mut to_lock = fp_probe_ids.clone();
    to_lock.push(machine_id);
    let locked = {
        let conn = TxConn::new(&mut *tx);
        lock_machines_ordered(&conn, &to_lock).await?
    };
    let Some(machine) = locked.get(&machine_id).cloned() else {
        return Err(ResolveAttemptError::Fatal(ResolveError::Ownership));
    };
    if machine.merged_into_id.is_some() {
        let conn = TxConn::new(&mut *tx);
        let survivor = follow_merged_unlocked(&conn, machine).await?;
        return Ok(ClaimFingerprintOutcome::Merged {
            survivor_id: survivor.id,
        });
    }
    if fingerprint.is_empty() {
        return Ok(ClaimFingerprintOutcome::Proceed {
            machine: Box::new(machine),
            merge_outcomes: Vec::new(),
        });
    }
    if !machine.fingerprint.is_empty() && machine.fingerprint != fingerprint {
        tracing::info!(
            dev_machine = %machine.id,
            "dev_machine.session_fingerprint_mismatch; not merging"
        );
        return Ok(ClaimFingerprintOutcome::Proceed {
            machine: Box::new(machine),
            merge_outcomes: Vec::new(),
        });
    }

    let others: Vec<dev_machine::Model> = fp_probe_ids
        .iter()
        .filter(|id| **id != machine.id)
        .filter_map(|id| locked.get(id))
        .filter(|m| is_active(m) && m.fingerprint == fingerprint)
        .cloned()
        .collect();

    if !others.is_empty() {
        let other_is_live = {
            let conn = TxConn::new(&mut *tx);
            any_has_live_session(&conn, &others, now).await?
        };
        if other_is_live {
            // Cloned VM safety: do not merge and do not stamp hash.
            tracing::info!(
                owner = %owner_id,
                dev_machine = %machine.id,
                "dev_machine.session_cloned_hash_live_peer; keeping separate without hash"
            );
            return Ok(ClaimFingerprintOutcome::Proceed {
                machine: Box::new(machine),
                merge_outcomes: Vec::new(),
            });
        }
        let merge_outcomes = {
            let conn = TxConn::new(&mut *tx);
            merge_others_into(&conn, owner_id, machine.id, &others, actor_id, now).await?
        };
        if machine.fingerprint.is_empty() {
            stamp_fingerprint_in_savepoint(tx, machine.id, fingerprint, now).await?;
        }
        let mut updated = machine;
        updated.fingerprint = fingerprint.to_owned();
        return Ok(ClaimFingerprintOutcome::Proceed {
            machine: Box::new(updated),
            merge_outcomes,
        });
    }

    if machine.fingerprint.is_empty() {
        stamp_fingerprint_in_savepoint(tx, machine.id, fingerprint, now).await?;
        let mut updated = machine;
        updated.fingerprint = fingerprint.to_owned();
        return Ok(ClaimFingerprintOutcome::Proceed {
            machine: Box::new(updated),
            merge_outcomes: Vec::new(),
        });
    }

    Ok(ClaimFingerprintOutcome::Proceed {
        machine: Box::new(machine),
        merge_outcomes: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID_FP: &str = "1079429538dca4891278de44ad4743539491f9d7b93a750dee9a274a7f7f1459";

    #[test]
    fn parse_machine_fingerprint_accepts_absent_empty_and_64_lower_hex() {
        assert_eq!(parse_machine_fingerprint(None).unwrap(), "");
        assert_eq!(parse_machine_fingerprint(Some("")).unwrap(), "");
        assert_eq!(parse_machine_fingerprint(Some("  \n\t ")).unwrap(), "");
        assert_eq!(parse_machine_fingerprint(Some(VALID_FP)).unwrap(), VALID_FP);
        assert_eq!(
            parse_machine_fingerprint(Some(&format!("  {VALID_FP}\n"))).unwrap(),
            VALID_FP
        );
    }

    #[test]
    fn parse_machine_fingerprint_rejects_malformed_values() {
        assert!(parse_machine_fingerprint(Some("abc")).is_err());
        assert!(parse_machine_fingerprint(Some(&VALID_FP.to_uppercase())).is_err());
        assert!(parse_machine_fingerprint(Some(&format!("{VALID_FP}0"))).is_err());
        let bad_char = format!("{}g", &VALID_FP[..63]);
        assert!(parse_machine_fingerprint(Some(&bad_char)).is_err());
    }

    #[test]
    fn parse_machine_fingerprint_json_handles_types() {
        assert_eq!(parse_machine_fingerprint_json(None).unwrap(), "");
        assert_eq!(
            parse_machine_fingerprint_json(Some(&Value::Null)).unwrap(),
            ""
        );
        assert_eq!(
            parse_machine_fingerprint_json(Some(&Value::String(VALID_FP.into()))).unwrap(),
            VALID_FP
        );
        assert!(parse_machine_fingerprint_json(Some(&Value::from(123))).is_err());
        assert!(parse_machine_fingerprint_json(Some(&Value::Bool(true))).is_err());
    }

    // -----------------------------------------------------------------------
    // Live Postgres tests covering every OPENDASH-516 acceptance criterion.
    // Skip cleanly when DATABASE_URL is unset (unit-only CI).
    // -----------------------------------------------------------------------

    const FP_A: &str = "1079429538dca4891278de44ad4743539491f9d7b93a750dee9a274a7f7f1459";
    const FP_B: &str = "2079429538dca4891278de44ad4743539491f9d7b93a750dee9a274a7f7f1459";

    async fn seed_user(pool: &sqlx::PgPool, label: &str) -> Uuid {
        let id = Uuid::new_v4();
        let now: sea_orm::prelude::DateTimeWithTimeZone = Utc::now().into();
        let uname = format!("{label}-{}", &id.simple().to_string()[..8]);
        let email = format!("{label}-{}@example.test", id.simple());
        let db = opendash_db::pool::sea_orm_connection(pool);
        opendash_db::entity::users::Entity::insert(opendash_db::entity::users::ActiveModel {
            id: Set(id),
            password: Set("!".to_owned()),
            last_login: Set(None),
            username: Set(uname.clone()),
            mobile_number: Set(None),
            email: Set(Some(email)),
            first_name: Set("Test".to_owned()),
            last_name: Set("User".to_owned()),
            avatar: Set(String::new()),
            date_joined: Set(now),
            created_at: Set(now),
            updated_at: Set(now),
            last_location: Set(String::new()),
            created_location: Set(String::new()),
            is_superuser: Set(false),
            is_managed: Set(false),
            is_password_expired: Set(false),
            is_active: Set(true),
            is_staff: Set(false),
            is_email_verified: Set(true),
            is_password_autoset: Set(false),
            token: Set(String::new()),
            user_timezone: Set("UTC".to_owned()),
            last_active: Set(None),
            last_login_time: Set(None),
            last_logout_time: Set(None),
            last_login_ip: Set(String::new()),
            last_logout_ip: Set(String::new()),
            last_login_medium: Set("email".to_owned()),
            last_login_uagent: Set(String::new()),
            token_updated_at: Set(None),
            is_bot: Set(false),
            cover_image: Set(None),
            display_name: Set(uname),
            avatar_asset_id: Set(None),
            cover_image_asset_id: Set(None),
            bot_type: Set(None),
            is_email_valid: Set(true),
            masked_at: Set(None),
            is_password_reset_required: Set(false),
        })
        .exec_without_returning(&db)
        .await
        .expect("seed user");
        id
    }

    async fn seed_workspace_and_pod(pool: &sqlx::PgPool, owner_id: Uuid) -> (Uuid, Uuid, Uuid) {
        let ws_id = Uuid::new_v4();
        let proj_id = Uuid::new_v4();
        let pod_id = Uuid::new_v4();
        let now: sea_orm::prelude::DateTimeWithTimeZone = Utc::now().into();
        let slug = format!("ws-{}", &ws_id.simple().to_string()[..8]);
        let ident = format!("P{}", proj_id.simple().to_string()[..6].to_uppercase());
        let db = opendash_db::pool::sea_orm_connection(pool);
        opendash_db::entity::workspaces::Entity::insert(
            opendash_db::entity::workspaces::ActiveModel {
                id: Set(ws_id),
                created_at: Set(now),
                updated_at: Set(now),
                name: Set(slug.clone()),
                logo: Set(None),
                slug: Set(slug),
                created_by_id: Set(Some(owner_id)),
                owner_id: Set(owner_id),
                updated_by_id: Set(Some(owner_id)),
                organization_size: Set(None),
                deleted_at: Set(None),
                logo_asset_id: Set(None),
                timezone: Set("UTC".to_owned()),
                background_color: Set(String::new()),
            },
        )
        .exec_without_returning(&db)
        .await
        .expect("seed workspace");
        opendash_db::entity::projects::Entity::insert(opendash_db::entity::projects::ActiveModel {
            id: Set(proj_id),
            created_at: Set(now),
            updated_at: Set(now),
            name: Set(ident.clone()),
            description: Set(String::new()),
            description_text: Set(None),
            description_html: Set(None),
            network: Set(2),
            identifier: Set(ident),
            created_by_id: Set(Some(owner_id)),
            default_assignee_id: Set(None),
            project_lead_id: Set(None),
            updated_by_id: Set(Some(owner_id)),
            workspace_id: Set(ws_id),
            emoji: Set(None),
            cycle_view: Set(true),
            module_view: Set(true),
            cover_image: Set(None),
            issue_views_view: Set(true),
            page_view: Set(true),
            estimate_id: Set(None),
            icon_prop: Set(None),
            intake_view: Set(false),
            archive_in: Set(0),
            close_in: Set(0),
            default_state_id: Set(None),
            logo_props: Set(serde_json::json!({})),
            archived_at: Set(None),
            is_time_tracking_enabled: Set(false),
            is_issue_type_enabled: Set(false),
            deleted_at: Set(None),
            guest_view_all_features: Set(false),
            timezone: Set("UTC".to_owned()),
            cover_image_asset_id: Set(None),
            external_id: Set(None),
            external_source: Set(None),
            members_can_edit_states: Set(false),
            repo_url: Set(String::new()),
            base_branch: Set(String::new()),
            agent_default_interval_seconds: Set(600),
            agent_default_max_ticks: Set(10),
            agent_ticking_enabled: Set(false),
            is_default: Set(false),
            agent_review_default_interval_seconds: Set(600),
            default_agent_executor: Set("local_runner".to_owned()),
            agent_test_default_interval_seconds: Set(600),
            dedicated_runner_lost_action: Set("fail_to_backlog".to_owned()),
            default_work_type: Set("software".to_owned()),
            settings: Set(serde_json::json!({})),
        })
        .exec_without_returning(&db)
        .await
        .expect("seed project");
        opendash_db::entity::pod::Entity::insert(opendash_db::entity::pod::ActiveModel {
            id: Set(pod_id),
            workspace_id: Set(ws_id),
            project_id: Set(proj_id),
            name: Set("default".to_owned()),
            description: Set(String::new()),
            created_by_id: Set(Some(owner_id)),
            is_default: Set(true),
            deleted_at: Set(None),
            created_at: Set(now),
            updated_at: Set(now),
        })
        .exec_without_returning(&db)
        .await
        .expect("seed pod");
        (ws_id, proj_id, pod_id)
    }

    async fn seed_runner(
        pool: &sqlx::PgPool,
        owner_id: Uuid,
        ws_id: Uuid,
        pod_id: Uuid,
        machine_id: Uuid,
        name: &str,
    ) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO runner (id, owner_id, workspace_id, dev_machine_id, pod_id, name, \
                host_label, provisioning, pod_dispatch, visibility, refresh_token_hash, \
                refresh_token_fingerprint, refresh_token_generation, previous_refresh_token_hash, \
                access_token_signing_key_version, enrollment_token_hash, enrollment_token_fingerprint, \
                capabilities, status, os, arch, runner_version, dev_metadata, protocol_version, \
                created_at, updated_at, revoked_reason) \
             VALUES ($1, $2, $3, $4, $5, $6, 'mac-mini', 'manual', 'pod_member', 0, '', '', 0, '', \
                1, '', '', '[]'::jsonb, 'offline', '', '', '', '{}'::jsonb, 4, now(), now(), '')",
        )
        .bind(id)
        .bind(owner_id)
        .bind(ws_id)
        .bind(machine_id)
        .bind(pod_id)
        .bind(name)
        .execute(pool)
        .await
        .expect("seed runner");
        id
    }

    async fn seed_machine_token(
        pool: &sqlx::PgPool,
        owner_id: Uuid,
        ws_id: Uuid,
        machine_id: Uuid,
        tag: &str,
    ) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO machine_token (id, user_id, dev_machine_id, workspace_id, host_label, \
                token_hash, token_fingerprint, label, is_service, created_at) \
             VALUES ($1, $2, $3, $4, 'mac-mini', $5, $6, 'machine: mac-mini', true, now())",
        )
        .bind(id)
        .bind(owner_id)
        .bind(machine_id)
        .bind(ws_id)
        .bind(format!("hash-{tag}-{}", id.simple()))
        .bind(&format!("{tag}{}", id.simple())[..16])
        .execute(pool)
        .await
        .expect("seed machine token");
        id
    }

    async fn seed_live_session(pool: &sqlx::PgPool, machine_id: Uuid, now: DateTime<Utc>) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO machine_session (id, dev_machine_id, protocol_version, created_at, \
                last_seen_at, revoked_at, revoked_reason) \
             VALUES ($1, $2, 4, $3, $3, NULL, '')",
        )
        .bind(id)
        .bind(machine_id)
        .bind(now)
        .execute(pool)
        .await
        .expect("seed live session");
        id
    }

    async fn cleanup_user(pool: &sqlx::PgPool, user_id: Uuid) {
        let _ = sqlx::query("DELETE FROM machine_session WHERE dev_machine_id IN (SELECT id FROM dev_machine WHERE owner_id = $1)")
            .bind(user_id)
            .execute(pool)
            .await;
        let _ = sqlx::query("DELETE FROM machine_token WHERE user_id = $1")
            .bind(user_id)
            .execute(pool)
            .await;
        let _ = sqlx::query("DELETE FROM runner WHERE owner_id = $1")
            .bind(user_id)
            .execute(pool)
            .await;
        let _ = sqlx::query(
            "DELETE FROM pod WHERE workspace_id IN (SELECT id FROM workspaces WHERE owner_id = $1)",
        )
        .bind(user_id)
        .execute(pool)
        .await;
        let _ = sqlx::query("DELETE FROM projects WHERE workspace_id IN (SELECT id FROM workspaces WHERE owner_id = $1)")
            .bind(user_id)
            .execute(pool)
            .await;
        let _ = sqlx::query("DELETE FROM workspaces WHERE owner_id = $1")
            .bind(user_id)
            .execute(pool)
            .await;
        let _ = sqlx::query("UPDATE dev_machine SET merged_into_id = NULL WHERE owner_id = $1")
            .bind(user_id)
            .execute(pool)
            .await;
        let _ = sqlx::query("DELETE FROM dev_machine WHERE owner_id = $1")
            .bind(user_id)
            .execute(pool)
            .await;
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(user_id)
            .execute(pool)
            .await;
    }

    #[tokio::test]
    async fn live_delete_config_reuses_record_and_same_hostname_stays_separate() {
        let Some(pool) = crate::read::test_support::pool().await else {
            return;
        };
        let user = seed_user(&pool, "reuse").await;
        let now = Utc::now();

        // 1. First sign-in creates a record with FP_A.
        let id1 = Uuid::new_v4();
        let mut tx = pool.begin().await.unwrap();
        let first = resolve_dev_machine(
            &mut tx,
            &ResolveMachineInput {
                user_id: user,
                dev_machine_id: Some(id1),
                host_label: "mac-mini",
                fingerprint: FP_A,
                provisioning: None,
                actor_id: user,
                now,
            },
        )
        .await
        .unwrap()
        .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(first.machine.id, id1);
        assert_eq!(first.machine.fingerprint, FP_A);

        // 2. Deleting config and signing in again with a fresh random UUID
        //    reuses the exact same record.
        let fresh_id = Uuid::new_v4();
        let mut tx = pool.begin().await.unwrap();
        let second = resolve_dev_machine(
            &mut tx,
            &ResolveMachineInput {
                user_id: user,
                dev_machine_id: Some(fresh_id),
                host_label: "mac-mini",
                fingerprint: FP_A,
                provisioning: None,
                actor_id: user,
                now,
            },
        )
        .await
        .unwrap()
        .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(second.machine.id, id1);

        // 3. A second computer with the SAME hostname ("mac-mini") and a
        //    different hardware hash (FP_B) stays completely separate.
        let other_computer_id = Uuid::new_v4();
        let mut tx = pool.begin().await.unwrap();
        let other = resolve_dev_machine(
            &mut tx,
            &ResolveMachineInput {
                user_id: user,
                dev_machine_id: Some(other_computer_id),
                host_label: "mac-mini",
                fingerprint: FP_B,
                provisioning: None,
                actor_id: user,
                now,
            },
        )
        .await
        .unwrap()
        .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(other.machine.id, other_computer_id);
        assert_ne!(other.machine.id, id1);
        assert_eq!(other.machine.fingerprint, FP_B);

        cleanup_user(&pool, user).await;
    }

    #[tokio::test]
    async fn live_two_records_merge_keep_runners_and_tokens_and_hide_tombstone() {
        let Some(pool) = crate::read::test_support::pool().await else {
            return;
        };
        let user = seed_user(&pool, "merge").await;
        let (ws1, _, pod1) = seed_workspace_and_pod(&pool, user).await;
        let (ws2, _, _) = seed_workspace_and_pod(&pool, user).await;
        let now = Utc::now();

        // Two existing records on the same computer: M1 (already stamped
        // with FP_A, offline, owns runner r1 + tokens for ws1 and ws2) and
        // M2 (older pre-upgrade record without hash, owns runner r2 + token
        // for ws1).
        let m1_id = Uuid::new_v4();
        let m2_id = Uuid::new_v4();
        {
            let mut tx = pool.begin().await.unwrap();
            resolve_dev_machine(
                &mut tx,
                &ResolveMachineInput {
                    user_id: user,
                    dev_machine_id: Some(m1_id),
                    host_label: "mac-mini",
                    fingerprint: FP_A,
                    provisioning: None,
                    actor_id: user,
                    now,
                },
            )
            .await
            .unwrap();
            resolve_dev_machine(
                &mut tx,
                &ResolveMachineInput {
                    user_id: user,
                    dev_machine_id: Some(m2_id),
                    host_label: "mac-mini",
                    fingerprint: "",
                    provisioning: None,
                    actor_id: user,
                    now,
                },
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();
        }
        let r1 = seed_runner(&pool, user, ws1, pod1, m1_id, "r1").await;
        let r2 = seed_runner(&pool, user, ws1, pod1, m2_id, "r2").await;
        let m1_ws1_tok = seed_machine_token(&pool, user, ws1, m1_id, "m1w1").await;
        let m1_ws2_tok = seed_machine_token(&pool, user, ws2, m1_id, "m1w2").await;
        let m2_ws1_tok = seed_machine_token(&pool, user, ws1, m2_id, "m2w1").await;

        // M2 reports FP_A when opening its machine session -> offline M1
        // merges into M2, keeping both runners, moving ws2's non-conflicting
        // token to M2, revoking M1's duplicate ws1 token, stamping FP_A on M2.
        let mut tx = pool.begin().await.unwrap();
        let outcome = claim_fingerprint(&mut tx, m2_id, FP_A, user, now)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        match outcome {
            ClaimFingerprintOutcome::Proceed {
                machine,
                merge_outcomes,
            } => {
                assert_eq!(machine.id, m2_id);
                assert_eq!(machine.fingerprint, FP_A);
                assert_eq!(merge_outcomes.len(), 1);
            }
            other => panic!("expected Proceed, got {other:?}"),
        }

        // Both runners now belong to M2.
        let db = opendash_db::pool::sea_orm_connection(&pool);
        for rid in [r1, r2] {
            let row = runner_entity::Entity::find_by_id(rid)
                .one(&db)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(row.dev_machine_id, Some(m2_id));
            assert!(row.revoked_at.is_none());
        }

        // M1 is marked merged_into M2 and hidden from machine_list.
        assert_eq!(merged_survivor_id(&db, m1_id).await.unwrap(), Some(m2_id));
        let listed = crate::runner_enroll::queries::manage_reads::machine_list(
            &db,
            user,
            ws1,
            0,
            now - chrono::Duration::seconds(90),
        )
        .await
        .unwrap();
        let listed_ids: Vec<Uuid> = listed.iter().map(|r| r.id).collect();
        assert_eq!(listed_ids, vec![m2_id]);

        // Token check: M1's ws2 token moved to M2; M1's ws1 token was
        // revoked because M2 already held one; M2's ws1 token stayed live.
        let moved_ws2 = opendash_db::entity::machine_token::Entity::find_by_id(m1_ws2_tok)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(moved_ws2.dev_machine_id, Some(m2_id));
        assert!(moved_ws2.revoked_at.is_none());

        let revoked_ws1 = opendash_db::entity::machine_token::Entity::find_by_id(m1_ws1_tok)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert!(revoked_ws1.revoked_at.is_some());

        let kept_ws1 = opendash_db::entity::machine_token::Entity::find_by_id(m2_ws1_tok)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(kept_ws1.dev_machine_id, Some(m2_id));
        assert!(kept_ws1.revoked_at.is_none());

        // Calling claim_fingerprint on the already-merged M1 tells the
        // daemon to switch to M2.
        let mut tx = pool.begin().await.unwrap();
        let merged_reply = claim_fingerprint(&mut tx, m1_id, FP_A, user, now)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert!(matches!(
            merged_reply,
            ClaimFingerprintOutcome::Merged { survivor_id } if survivor_id == m2_id
        ));

        cleanup_user(&pool, user).await;
    }

    #[tokio::test]
    async fn live_cloned_vms_connected_simultaneously_stay_separate() {
        let Some(pool) = crate::read::test_support::pool().await else {
            return;
        };
        let user = seed_user(&pool, "cloned").await;
        let now = Utc::now();

        // VM 1 signs in with FP_A and opens a live session.
        let vm1_id = Uuid::new_v4();
        {
            let mut tx = pool.begin().await.unwrap();
            let vm1 = resolve_dev_machine(
                &mut tx,
                &ResolveMachineInput {
                    user_id: user,
                    dev_machine_id: Some(vm1_id),
                    host_label: "vm-clone",
                    fingerprint: FP_A,
                    provisioning: None,
                    actor_id: user,
                    now,
                },
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(vm1.machine.id, vm1_id);
            assert_eq!(vm1.machine.fingerprint, FP_A);
            tx.commit().await.unwrap();
        }
        seed_live_session(&pool, vm1_id, now).await;

        // VM 2 (cloned OS image -> same FP_A) signs in while VM 1 is connected.
        // It must get its own record WITHOUT the hash and must NOT merge VM 1.
        let vm2_id = Uuid::new_v4();
        {
            let mut tx = pool.begin().await.unwrap();
            let vm2 = resolve_dev_machine(
                &mut tx,
                &ResolveMachineInput {
                    user_id: user,
                    dev_machine_id: Some(vm2_id),
                    host_label: "vm-clone",
                    fingerprint: FP_A,
                    provisioning: None,
                    actor_id: user,
                    now,
                },
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(vm2.machine.id, vm2_id);
            assert_eq!(vm2.machine.fingerprint, "");
            assert!(vm2.merge_outcomes.is_empty());
            tx.commit().await.unwrap();
        }

        // VM 2 opens its machine session reporting FP_A while VM 1 is still
        // connected -> must stay separate without the hash and never merge.
        {
            let mut tx = pool.begin().await.unwrap();
            let claim = claim_fingerprint(&mut tx, vm2_id, FP_A, user, now)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            match claim {
                ClaimFingerprintOutcome::Proceed {
                    machine,
                    merge_outcomes,
                } => {
                    assert_eq!(machine.id, vm2_id);
                    assert_eq!(machine.fingerprint, "");
                    assert!(merge_outcomes.is_empty());
                }
                other => panic!("expected Proceed, got {other:?}"),
            }
        }
        seed_live_session(&pool, vm2_id, now).await;

        // VM 2 signs in again with its random ID + FP_A while VM 1 is live ->
        // still finds VM 2 by its random ID, still no hash, still separate!
        {
            let mut tx = pool.begin().await.unwrap();
            let vm2_again = resolve_dev_machine(
                &mut tx,
                &ResolveMachineInput {
                    user_id: user,
                    dev_machine_id: Some(vm2_id),
                    host_label: "vm-clone",
                    fingerprint: FP_A,
                    provisioning: None,
                    actor_id: user,
                    now,
                },
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(vm2_again.machine.id, vm2_id);
            assert_eq!(vm2_again.machine.fingerprint, "");
            tx.commit().await.unwrap();
        }

        // VM 1 is untouched and still owns FP_A.
        let db = opendash_db::pool::sea_orm_connection(&pool);
        let vm1_row = dev_machine::Entity::find_by_id(vm1_id)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(vm1_row.fingerprint, FP_A);
        assert!(vm1_row.revoked_at.is_none());
        assert!(vm1_row.merged_into_id.is_none());

        cleanup_user(&pool, user).await;
    }

    #[tokio::test]
    async fn live_two_accounts_same_computer_and_older_cli_without_hash() {
        let Some(pool) = crate::read::test_support::pool().await else {
            return;
        };
        let user_a = seed_user(&pool, "acct-a").await;
        let user_b = seed_user(&pool, "acct-b").await;
        let now = Utc::now();

        // Account A signs in on this computer (FP_A).
        let a_id = Uuid::new_v4();
        {
            let mut tx = pool.begin().await.unwrap();
            let a = resolve_dev_machine(
                &mut tx,
                &ResolveMachineInput {
                    user_id: user_a,
                    dev_machine_id: Some(a_id),
                    host_label: "shared-mac",
                    fingerprint: FP_A,
                    provisioning: None,
                    actor_id: user_a,
                    now,
                },
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(a.machine.id, a_id);
            tx.commit().await.unwrap();
        }

        // Account B signs in on the SAME computer with FP_A (even if passing
        // A's dev_machine_id): gets its own record; A's record is untouched.
        {
            let mut tx = pool.begin().await.unwrap();
            let b = resolve_dev_machine(
                &mut tx,
                &ResolveMachineInput {
                    user_id: user_b,
                    dev_machine_id: Some(a_id),
                    host_label: "shared-mac",
                    fingerprint: FP_A,
                    provisioning: None,
                    actor_id: user_b,
                    now,
                },
            )
            .await
            .unwrap()
            .unwrap();
            assert_ne!(b.machine.id, a_id);
            assert_eq!(b.machine.owner_id, user_b);
            assert_eq!(b.machine.fingerprint, FP_A);
            tx.commit().await.unwrap();
        }

        // Older CLI without a hash passing another user's dev_machine_id
        // still gets Ownership (404 dev_machine_not_found).
        {
            let mut tx = pool.begin().await.unwrap();
            let err = resolve_dev_machine(
                &mut tx,
                &ResolveMachineInput {
                    user_id: user_b,
                    dev_machine_id: Some(a_id),
                    host_label: "shared-mac",
                    fingerprint: "",
                    provisioning: None,
                    actor_id: user_b,
                    now,
                },
            )
            .await
            .unwrap_err();
            assert!(matches!(err, ResolveError::Ownership));
            tx.rollback().await.unwrap();
        }

        // Older CLI without a hash with its own random UUID works normally.
        let legacy_id = Uuid::new_v4();
        {
            let mut tx = pool.begin().await.unwrap();
            let created = resolve_dev_machine(
                &mut tx,
                &ResolveMachineInput {
                    user_id: user_b,
                    dev_machine_id: Some(legacy_id),
                    host_label: "old-cli",
                    fingerprint: "",
                    provisioning: None,
                    actor_id: user_b,
                    now,
                },
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(created.machine.id, legacy_id);
            assert_eq!(created.machine.fingerprint, "");
            tx.commit().await.unwrap();
        }

        cleanup_user(&pool, user_a).await;
        cleanup_user(&pool, user_b).await;
    }

    #[tokio::test]
    async fn live_two_simultaneous_first_signins_converge_to_one_record() {
        let Some(pool) = crate::read::test_support::pool().await else {
            return;
        };
        let user = seed_user(&pool, "race").await;
        let now = Utc::now();

        let id1 = Uuid::new_v4();
        let id2 = Uuid::new_v4();
        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));

        let run_one = |pool: sqlx::PgPool,
                       id: Uuid,
                       barrier: std::sync::Arc<tokio::sync::Barrier>| async move {
            barrier.wait().await;
            let mut tx = pool.begin().await.unwrap();
            let resolved = resolve_dev_machine(
                &mut tx,
                &ResolveMachineInput {
                    user_id: user,
                    dev_machine_id: Some(id),
                    host_label: "racing-box",
                    fingerprint: FP_A,
                    provisioning: None,
                    actor_id: user,
                    now,
                },
            )
            .await
            .unwrap()
            .unwrap();
            tx.commit().await.unwrap();
            resolved.machine.id
        };

        let (r1, r2) = tokio::join!(
            run_one(pool.clone(), id1, barrier.clone()),
            run_one(pool.clone(), id2, barrier),
        );
        assert_eq!(
            r1, r2,
            "both simultaneous sign-ins must converge onto one record"
        );

        let db = opendash_db::pool::sea_orm_connection(&pool);
        let rows = dev_machine::Entity::find()
            .filter(dev_machine::Column::OwnerId.eq(user))
            .filter(dev_machine::Column::RevokedAt.is_null())
            .filter(dev_machine::Column::MergedIntoId.is_null())
            .all(&db)
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, r1);
        assert_eq!(rows[0].fingerprint, FP_A);

        cleanup_user(&pool, user).await;
    }

    #[tokio::test]
    async fn live_delete_survivor_cleans_merged_tombstone_fks() {
        let Some(pool) = crate::read::test_support::pool().await else {
            return;
        };
        let user = seed_user(&pool, "del-merged").await;
        let (ws1, _, pod1) = seed_workspace_and_pod(&pool, user).await;
        let now = Utc::now();

        let m1_id = Uuid::new_v4();
        let m2_id = Uuid::new_v4();
        {
            let mut tx = pool.begin().await.unwrap();
            resolve_dev_machine(
                &mut tx,
                &ResolveMachineInput {
                    user_id: user,
                    dev_machine_id: Some(m1_id),
                    host_label: "mac-mini",
                    fingerprint: FP_A,
                    provisioning: None,
                    actor_id: user,
                    now,
                },
            )
            .await
            .unwrap();
            resolve_dev_machine(
                &mut tx,
                &ResolveMachineInput {
                    user_id: user,
                    dev_machine_id: Some(m2_id),
                    host_label: "mac-mini",
                    fingerprint: "",
                    provisioning: None,
                    actor_id: user,
                    now,
                },
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();
        }
        // Seed every child table on M1 (revoked runner, duplicate workspace
        // token that will be revoked on merge, old session, consumed handoff
        // code, and engine credential) plus a live token on M2.
        let r_revoked = seed_runner(&pool, user, ws1, pod1, m1_id, "r-rev").await;
        sqlx::query("UPDATE runner SET revoked_at = now() WHERE id = $1")
            .bind(r_revoked)
            .execute(&pool)
            .await
            .unwrap();
        let m1_tok = seed_machine_token(&pool, user, ws1, m1_id, "m1d1").await;
        let _m2_tok = seed_machine_token(&pool, user, ws1, m2_id, "m2d1").await;
        let old_session =
            seed_live_session(&pool, m1_id, now - chrono::Duration::seconds(300)).await;
        let _ = old_session;
        sqlx::query(
            "INSERT INTO desktop_handoff_code \
                (id, code_hash, fingerprint, challenge, created_at, expires_at, consumed_at, \
                 dev_machine_id, machine_token_id, user_id) \
             VALUES ($1, $2, '1234567890abcdef', 'chal', $3, $3, $3, $4, $5, $6)",
        )
        .bind(Uuid::new_v4())
        .bind(format!("code-hash-{}", Uuid::new_v4().simple()))
        .bind(now)
        .bind(m1_id)
        .bind(m1_tok)
        .bind(user)
        .execute(&pool)
        .await
        .unwrap();

        // Merge M1 into M2 via claim_fingerprint.
        {
            let mut tx = pool.begin().await.unwrap();
            claim_fingerprint(&mut tx, m2_id, FP_A, user, now)
                .await
                .unwrap();
            tx.commit().await.unwrap();
        }

        // Now delete the surviving machine M2 inside a transaction (real
        // deferred FKs checked on commit). Must succeed without 23503!
        {
            let mut tx = pool.begin().await.unwrap();
            let conn = TxConn::new(&mut tx);
            crate::runner_enroll::delete::delete_machine_sessions(&conn, m2_id)
                .await
                .unwrap();
            crate::runner_enroll::delete::null_runner_machines(&conn, m2_id)
                .await
                .unwrap();
            crate::domain::tokens::revoke_tokens_for_dev_machine(&conn, m2_id, now)
                .await
                .unwrap();
            crate::domain::tokens::clear_token_dev_machines(&conn, m2_id)
                .await
                .unwrap();
            crate::runner_enroll::delete::delete_machine_opendash_agent_credentials(&conn, m2_id)
                .await
                .unwrap();
            crate::runner_enroll::delete::delete_machine_row(&conn, m2_id)
                .await
                .unwrap();
            tx.commit().await.unwrap();
        }

        // Both survivor and merged tombstone are gone; the revoked runner
        // survived with dev_machine_id = NULL.
        let db = opendash_db::pool::sea_orm_connection(&pool);
        assert!(dev_machine::Entity::find_by_id(m1_id)
            .one(&db)
            .await
            .unwrap()
            .is_none());
        assert!(dev_machine::Entity::find_by_id(m2_id)
            .one(&db)
            .await
            .unwrap()
            .is_none());
        let detached = runner_entity::Entity::find_by_id(r_revoked)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(detached.dev_machine_id, None);

        cleanup_user(&pool, user).await;
    }
}
