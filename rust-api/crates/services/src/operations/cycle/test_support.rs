//! Shared live-db fixtures for the cycle operation tests.

use std::future::Future;
use std::pin::Pin;
use std::str::FromStr;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use pidash_db::config::Settings;
use pidash_db::entity::{cycle_issues, cycles, user_favorites};
use sea_orm::EntityTrait;
use serde_json::{Map, Value};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::PgPool;
use uuid::Uuid;

use crate::domain::activity::TaskEnqueueHook;
use crate::domain::issues_move::{MoveCreationOutboxes, MoveDrainError, MovePostCommitHook};
use crate::domain::transition::IssueTransitionHook;
use crate::operations::actor::{Actor, Credential, Surface};
use crate::operations::deps::{Deps, EffectPolicy};
use crate::orchestration::entries::{FireOutcome, FireRequest};

struct StubTransition;

impl IssueTransitionHook for StubTransition {
    fn enqueue_completion_comment(
        &self,
        _issue_id: Uuid,
        _prev_state_id: Option<Uuid>,
        _current_state_id: Option<Uuid>,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async {})
    }

    fn fire(
        &self,
        _actor_id: Uuid,
        _request: FireRequest,
    ) -> Pin<Box<dyn Future<Output = Result<FireOutcome, ()>> + Send + '_>> {
        Box::pin(async { Ok(FireOutcome::NoTransition) })
    }
}

struct StubEnqueue;

impl TaskEnqueueHook for StubEnqueue {
    fn enqueue_task(
        &self,
        _task: &str,
        _args: Vec<Value>,
        _kwargs: Map<String, Value>,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async {})
    }
}

struct StubMove;

impl MovePostCommitHook for StubMove {
    fn drain_creation(
        &self,
        _outboxes: MoveCreationOutboxes,
        _terminal_created_by: Option<Uuid>,
    ) -> Pin<Box<dyn Future<Output = Result<(), MoveDrainError>> + Send + '_>> {
        Box::pin(async { Ok(()) })
    }

    fn drain_pod(
        &self,
        _pod_id: Uuid,
    ) -> Pin<Box<dyn Future<Output = Result<(), MoveDrainError>> + Send + '_>> {
        Box::pin(async { Ok(()) })
    }

    fn send_cancel(
        &self,
        _runner_id: Uuid,
        _run_id: Uuid,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async {})
    }
}

pub(crate) async fn scratch_pool(max_connections: u32) -> Option<PgPool> {
    let url = match std::env::var("DATABASE_URL") {
        Ok(url) => url,
        Err(_) => {
            eprintln!("skipping live-db test: DATABASE_URL is not set");
            return None;
        }
    };
    let options = PgConnectOptions::from_str(&url).expect("parse scratch DATABASE_URL");
    Some(
        PgPoolOptions::new()
            .max_connections(max_connections)
            .connect_with(options)
            .await
            .expect("connect to scratch DATABASE_URL"),
    )
}

pub(crate) fn test_deps(pool: PgPool) -> Deps {
    let orm = pidash_db::pool::sea_orm_connection(&pool);
    let transition: Arc<dyn IssueTransitionHook> = Arc::new(StubTransition);
    let enqueue: Arc<dyn TaskEnqueueHook> = Arc::new(StubEnqueue);
    let move_hook: Arc<dyn MovePostCommitHook> = Arc::new(StubMove);
    Deps::new(
        pool,
        orm,
        transition,
        enqueue,
        move_hook,
        EffectPolicy::Inline,
        Arc::new(Settings::test_defaults()),
    )
}

pub(crate) fn test_actor(user_id: Uuid) -> Actor {
    Actor {
        user_id,
        timezone: Some("UTC".to_owned()),
        credential: Credential::Session,
        surface: Surface::Web,
        run: None,
    }
}

pub(crate) async fn seed_workspace_member(
    pool: &PgPool,
    workspace_id: Uuid,
    member_id: Uuid,
    role: i16,
) {
    sqlx::query(
        "INSERT INTO workspace_members (id, workspace_id, member_id, role, is_active, \
         view_props, default_props, issue_props, explored_features, \
         getting_started_checklist, tips, created_at, updated_at) VALUES ($1, $2, $3, $4, \
         true, '{}', '{}', '{}', '{}', '{}', '{}', now(), now())",
    )
    .bind(Uuid::new_v4())
    .bind(workspace_id)
    .bind(member_id)
    .bind(role)
    .execute(pool)
    .await
    .expect("seed workspace member");
}

pub(crate) async fn seed_project_member(
    pool: &PgPool,
    workspace_id: Uuid,
    project_id: Uuid,
    member_id: Uuid,
    role: i16,
) {
    sqlx::query(
        "INSERT INTO project_members (id, created_at, updated_at, role, project_id, \
         workspace_id, view_props, default_props, sort_order, preferences, is_active, \
         member_id) VALUES ($1, now(), now(), $2, $3, $4, '{}', '{}', 65535, '{}', true, $5)",
    )
    .bind(Uuid::new_v4())
    .bind(role)
    .bind(project_id)
    .bind(workspace_id)
    .bind(member_id)
    .execute(pool)
    .await
    .expect("seed project member");
}

pub(crate) async fn seed_cycle(
    pool: &PgPool,
    workspace_id: Uuid,
    project_id: Uuid,
    end_date: Option<DateTime<Utc>>,
) -> Uuid {
    let id = Uuid::new_v4();
    let owner: Uuid = sqlx::query_scalar("SELECT owner_id FROM workspaces WHERE id = $1")
        .bind(workspace_id)
        .fetch_one(pool)
        .await
        .expect("workspace owner");
    sqlx::query(
        "INSERT INTO cycles (id, created_at, updated_at, name, description, start_date, \
         end_date, created_by_id, owned_by_id, project_id, updated_by_id, workspace_id, \
         view_props, sort_order, external_id, external_source, progress_snapshot, archived_at, \
         logo_props, deleted_at, timezone, version) VALUES ($1, now(), now(), 'Test cycle', \
         '', NULL, $2, $3, $3, $4, NULL, $5, '{}', 65535, NULL, NULL, '{}', NULL, '{}', NULL, \
         'UTC', 1)",
    )
    .bind(id)
    .bind(end_date)
    .bind(owner)
    .bind(project_id)
    .bind(workspace_id)
    .execute(pool)
    .await
    .expect("seed cycle");
    id
}

pub(crate) async fn seed_favorite(
    pool: &PgPool,
    workspace_id: Uuid,
    project_id: Uuid,
    entity_type: &str,
    entity_id: Uuid,
    user_id: Uuid,
) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO user_favorites (id, created_at, updated_at, entity_type, \
         entity_identifier, name, is_folder, sequence, created_by_id, parent_id, project_id, \
         updated_by_id, user_id, workspace_id, deleted_at) VALUES ($1, now(), now(), $2, $3, \
         'fav', false, 65535, NULL, NULL, $4, NULL, $5, $6, NULL)",
    )
    .bind(id)
    .bind(entity_type)
    .bind(entity_id)
    .bind(project_id)
    .bind(user_id)
    .bind(workspace_id)
    .execute(pool)
    .await
    .expect("seed favorite");
    id
}

pub(crate) async fn seed_second_project(pool: &PgPool, workspace_id: Uuid) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO projects (id, name, description, network, identifier, workspace_id, \
         created_by_id, cycle_view, module_view, issue_views_view, page_view, intake_view, \
         archive_in, close_in, logo_props, is_time_tracking_enabled, is_issue_type_enabled, \
         guest_view_all_features, timezone, members_can_edit_states, repo_url, base_branch, \
         agent_default_interval_seconds, agent_default_max_ticks, agent_ticking_enabled, \
         is_default, agent_review_default_interval_seconds, default_agent_executor, \
         agent_test_default_interval_seconds, created_at, updated_at) VALUES ($1, \
         'Other Project', '', 0, 'OTHER', $2, NULL, true, true, true, true, false, 0, 0, \
         '{}', true, true, false, 'UTC', false, '', '', 0, 0, false, false, 0, '', 0, \
         now(), now())",
    )
    .bind(id)
    .bind(workspace_id)
    .execute(pool)
    .await
    .expect("seed second project");
    id
}

pub(crate) async fn seed_cycle_issue(
    pool: &PgPool,
    workspace_id: Uuid,
    project_id: Uuid,
    cycle_id: Uuid,
    issue_id: Uuid,
) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO cycle_issues (id, created_at, updated_at, created_by_id, cycle_id, \
         issue_id, project_id, updated_by_id, workspace_id, deleted_at) VALUES ($1, now(), \
         now(), NULL, $2, $3, $4, NULL, $5, NULL)",
    )
    .bind(id)
    .bind(cycle_id)
    .bind(issue_id)
    .bind(project_id)
    .bind(workspace_id)
    .execute(pool)
    .await
    .expect("seed cycle issue");
    id
}

pub(crate) async fn fetch_cycle_issue(deps: &Deps, id: Uuid) -> cycle_issues::Model {
    cycle_issues::Entity::find_by_id(id)
        .one(deps.orm())
        .await
        .expect("query cycle issue")
        .expect("cycle issue row")
}

pub(crate) async fn fetch_cycle(deps: &Deps, id: Uuid) -> cycles::Model {
    cycles::Entity::find_by_id(id)
        .one(deps.orm())
        .await
        .expect("query cycle")
        .expect("cycle row")
}

pub(crate) async fn favorite_deleted_at(deps: &Deps, id: Uuid) -> Option<DateTime<Utc>> {
    user_favorites::Entity::find_by_id(id)
        .one(deps.orm())
        .await
        .expect("query favorite")
        .expect("favorite row")
        .deleted_at
        .map(|at| at.with_timezone(&Utc))
}
