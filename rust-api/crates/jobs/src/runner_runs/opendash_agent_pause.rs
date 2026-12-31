//! Engine-credential expiry sweep (#2910, NEWPIDASH-50).
//!
//! Port of `pause_pidash_agents_with_expired_credentials`
//! (`apps/api/pi_dash/runner/tasks.py`, beat schedule
//! `runner-pause-engines-with-expired-credentials` at `crontab(-1)`
//! every five minutes, `apps/api/pi_dash/celery.py`).
//!
//! The driver is the domain function
//! ([`opendash_services::domain::opendash_agent_state::pause_opendash_agents_with_expired_credentials`]):
//! every new-path, non-revoked machine still `active` whose engine
//! credential ran out gets an `engine_sign_in_required` auto-pause.
//! The beat entry lives in `schedule.rs`; the task and beat names are
//! Django's own (`runner.tasks` / `celery.beat_schedule`).

#![forbid(unsafe_code)]

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use chrono::Utc;
use sqlx::PgPool;

use crate::queue::JobRow;
use crate::worker::{Handler, HandlerError, Registry, Verdict};

/// The beat task name (`runner/tasks.py`).
pub const OPENDASH_AGENT_PAUSE_TASK: &str = "runner.pause_engines_with_expired_credentials";

/// The `celery.py` beat entry name for this task.
pub const OPENDASH_AGENT_PAUSE_BEAT_NAME: &str = "runner-pause-engines-with-expired-credentials";

fn pause_engines_handler(pool: PgPool) -> Handler {
    Arc::new(move |_job: JobRow| {
        let pool = pool.clone();
        let fut: Pin<Box<dyn Future<Output = Result<Verdict, HandlerError>> + Send>> = Box::pin(
            async move {
                let sea = opendash_db::pool::sea_orm_connection(&pool);
                let (_paused, effects) =
                    opendash_services::domain::opendash_agent_state::pause_opendash_agents_with_expired_credentials(
                        &sea,
                        Utc::now(),
                    )
                    .await
                    .map_err(|error| error.to_string())?;
                if !effects.drain_pod_ids.is_empty() || !effects.drain_runner_ids.is_empty() {
                    // Mirror Django's on_commit drains: pause drains pods,
                    // resume (not exercised here) would drain runners. Here
                    // only the pause arm fires.
                    let runner = opendash_db::config::Settings::test_defaults().runner;
                    let redis = opendash_db::redis::client_from_settings(
                        &opendash_db::config::Settings::test_defaults(),
                    );
                    for pod_id in &effects.drain_pod_ids {
                        let _ = opendash_services::runner_sessions::live_drains::drain_pod_by_id(
                            &pool,
                            redis.as_ref(),
                            &runner,
                            *pod_id,
                        )
                        .await;
                    }
                    for runner_id in &effects.drain_runner_ids {
                        let _ =
                            opendash_services::runner_sessions::live_drains::drain_for_runner_by_id(
                                &pool,
                                redis.as_ref(),
                                &runner,
                                *runner_id,
                            )
                            .await;
                    }
                }
                Ok(Verdict::Ack)
            },
        );
        fut
    })
}

/// Register the expiry-sweep task handler. Like every other port, this
/// only builds the handler table.
pub fn register_opendash_agent_pause_tasks(registry: &mut Registry, pool: PgPool) {
    registry.register(OPENDASH_AGENT_PAUSE_TASK, pause_engines_handler(pool));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::{HandlerError, Verdict};

    #[test]
    fn task_and_beat_names_match_django() {
        assert_eq!(
            OPENDASH_AGENT_PAUSE_TASK,
            "runner.pause_engines_with_expired_credentials"
        );
        assert_eq!(
            OPENDASH_AGENT_PAUSE_BEAT_NAME,
            "runner-pause-engines-with-expired-credentials"
        );
        assert_eq!(crate::runner_runs::TASK_NAMES.len(), 17);
        assert!(crate::runner_runs::is_runner_runs_task(
            OPENDASH_AGENT_PAUSE_TASK
        ));
    }

    #[tokio::test]
    async fn register_owns_the_sweep() {
        let pool =
            sqlx::PgPool::connect_lazy("postgres://localhost:1/unused").expect("lazy pool builds");
        let mut registry = Registry::new();
        assert!(!registry.owns(OPENDASH_AGENT_PAUSE_TASK));
        register_opendash_agent_pause_tasks(&mut registry, pool);
        assert!(registry.owns(OPENDASH_AGENT_PAUSE_TASK), "sweep registered");
    }

    #[tokio::test]
    async fn handler_without_database_fails_not_acks() {
        // The pool hosts no database: the handler must surface the
        // failure as an error, never ack work it did not do.
        let pool =
            sqlx::PgPool::connect_lazy("postgres://localhost:1/unused").expect("lazy pool builds");
        let handler = pause_engines_handler(pool);
        let now = chrono::Utc::now();
        let job = JobRow {
            id: 1,
            celery_id: "00000000-0000-0000-0000-000000000000".to_owned(),
            task: OPENDASH_AGENT_PAUSE_TASK.to_owned(),
            args: serde_json::Value::Array(vec![]),
            kwargs: serde_json::Value::Object(Default::default()),
            queue: "default".to_owned(),
            status: "queued".to_owned(),
            attempts: 0,
            max_retries: 3,
            visible_at: now,
            claimed_at: None,
            claimed_by: None,
            created_at: now,
            last_error: None,
        };
        let outcome: Result<Verdict, HandlerError> = handler(job).await;
        assert!(outcome.is_err());
    }
}
