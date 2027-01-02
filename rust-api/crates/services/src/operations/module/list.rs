//! The shared "list modules" operation: the web bare list and the v1
//! paginated list.
//!
//! Authorization runs through [`Action::ModuleList`] for the project
//! (`authorize_project`): any active project role, with the shared
//! workspace-admin bypass and the archived-project allowance. The typed
//! query selects the frontend's include (web annotated rows or v1 rows
//! plus member ids) and the paging window; the operation returns loaded
//! rows and paging data — never a rendered body or a wire field name.

use crate::operations::actor::Actor;
use crate::operations::authz::{authorize_project, Action, ProjectGrant, ProjectRef};
use crate::operations::deps::Deps;
use crate::operations::error::OpError;
use crate::paginator::{offset_window, Cursor, PageError};
use crate::read::module_expand::{load_module_expand_rows, ModuleExpandNeed, ModuleExpandRows};
use crate::read::module_list::{
    load_v1_module_list, load_v1_module_members, load_web_module_list, ModuleListRow,
    ModuleListScope,
};

/// Which row shape the list loads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModuleListInclude {
    /// Web annotated rows: favorite flag, estimate sums, live member ids,
    /// favorite-first order.
    Web,
    /// v1 rows: base columns plus the count annotations, `-created_at`
    /// order, and each row's member ids loaded in user-created order
    /// (including soft-deleted bridge rows).
    V1,
}

/// The paging a caller asks for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ModuleListWindow {
    /// Return every row (web).
    All,
    /// One offset window over the evaluated rows (v1).
    Offset { per_page: i64, cursor: Cursor },
}

/// The typed module-list query.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModuleListQuery {
    pub scope: ModuleListScope,
    pub include: ModuleListInclude,
    pub window: ModuleListWindow,
}

impl ModuleListQuery {
    /// The web list: all live rows, annotated row shape.
    pub fn web() -> Self {
        Self {
            scope: ModuleListScope::Live,
            include: ModuleListInclude::Web,
            window: ModuleListWindow::All,
        }
    }

    /// The v1 list: one offset window over live rows.
    pub fn v1(per_page: i64, cursor: Cursor) -> Self {
        Self {
            scope: ModuleListScope::Live,
            include: ModuleListInclude::V1,
            window: ModuleListWindow::Offset { per_page, cursor },
        }
    }
}

/// A failure while loading a module list.
#[derive(Debug)]
pub enum ModuleListError {
    /// Authorization refusal from the authorize step.
    Auth(OpError),
    /// A paging parameter was rejected (`BadPaginationError` detail).
    BadDetail(String),
    /// Generic backend failure.
    ServerError,
}

impl From<OpError> for ModuleListError {
    fn from(error: OpError) -> Self {
        ModuleListError::Auth(error)
    }
}

impl From<crate::read::Error> for ModuleListError {
    fn from(_: crate::read::Error) -> Self {
        ModuleListError::ServerError
    }
}

fn page_error(error: PageError) -> ModuleListError {
    use PageError as E;
    match error {
        E::InvalidCursor
        | E::InvalidPerPage
        | E::PerPageTooLarge(_)
        | E::OffsetTooLarge
        | E::NegativeOffset => ModuleListError::BadDetail(error.detail()),
        E::NegativeSlice | E::ZeroLimit | E::NonFiniteCursor | E::MissingOrderKey => {
            ModuleListError::ServerError
        }
    }
}

/// The loaded module page.
#[derive(Debug)]
pub struct ModuleListPage {
    pub rows: Vec<ModuleListRow>,
    /// Total rows before the paging window.
    pub total_count: usize,
    /// Requested page size (`None` for the unpaged web list).
    pub per_page: Option<i64>,
    /// Requested page offset (`0` when unpaged).
    pub offset: i128,
    /// Whether another row exists past this window.
    pub has_more: bool,
}

/// Authorize `module.list` for `project`.
pub async fn authorize(
    deps: &Deps,
    actor: &Actor,
    project: ProjectRef<'_>,
) -> Result<ProjectGrant, OpError> {
    authorize_project(deps, actor, Action::ModuleList, project, None).await
}

/// Authorize and load the requested module list.
pub async fn list(
    deps: &Deps,
    actor: &Actor,
    project: ProjectRef<'_>,
    query: &ModuleListQuery,
) -> Result<ModuleListPage, ModuleListError> {
    let grant = authorize(deps, actor, project).await?;
    list_with_authz(deps, &grant, query).await
}

/// Load the requested module list under an already authorized grant.
pub async fn list_with_authz(
    deps: &Deps,
    grant: &ProjectGrant,
    query: &ModuleListQuery,
) -> Result<ModuleListPage, ModuleListError> {
    let slug = grant.workspace_slug();
    let project_id = grant.project_id();
    let user_id = grant.actor().user_id;
    let mut rows = match query.include {
        ModuleListInclude::Web => {
            load_web_module_list(deps.pool(), slug, project_id, user_id, query.scope).await?
        }
        ModuleListInclude::V1 => {
            let mut rows = load_v1_module_list(deps.pool(), slug, project_id, query.scope).await?;
            for row in &mut rows {
                row.members = Some(load_v1_module_members(deps.pool(), row.id).await?);
            }
            rows
        }
    };
    let total_count = rows.len();
    match query.window {
        ModuleListWindow::All => Ok(ModuleListPage {
            rows,
            total_count,
            per_page: None,
            offset: 0,
            has_more: false,
        }),
        ModuleListWindow::Offset { per_page, cursor } => {
            let window = offset_window(per_page, cursor.offset, cursor.value, cursor.is_prev, None)
                .map_err(page_error)?;
            let start = (window.offset as usize).min(total_count);
            let stop = (window.stop as usize).min(total_count);
            if !cursor.value.equals_limit(per_page) && cursor.is_prev {
                return Err(ModuleListError::ServerError);
            }
            let window_len = stop.saturating_sub(start);
            let has_more = window_len as i64 > per_page;
            let trim = usize::try_from(per_page)
                .unwrap_or(usize::MAX)
                .min(window_len);
            let selected = rows
                .drain(start..start.saturating_add(trim))
                .collect::<Vec<_>>();
            Ok(ModuleListPage {
                rows: selected,
                total_count,
                per_page: Some(per_page),
                offset: cursor.offset,
                has_more,
            })
        }
    }
}

/// Load the v1 expansion rows requested by a rendered module row.
pub async fn load_expansions(
    deps: &Deps,
    row: &ModuleListRow,
    need: ModuleExpandNeed,
) -> Result<ModuleExpandRows, OpError> {
    load_module_expand_rows(
        deps.pool(),
        row.project_id,
        row.workspace_id,
        row.created_by_id,
        row.updated_by_id,
        need,
    )
    .await
    .map_err(|_| OpError::Internal)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operations::authz::GrantBasis;
    use crate::operations::cycle::test_support::{
        scratch_pool, seed_favorite, seed_project_member, seed_second_project,
        seed_workspace_member, test_actor, test_deps,
    };
    use crate::operations::error::ForbidReason;
    use crate::operations::module::test_support::seed_module;
    use crate::read::module_expand::ModuleExpandNeed;
    use crate::read::test_support::{seed_world, World};
    use sqlx::PgPool;
    use uuid::Uuid;

    async fn member_world(pool: &PgPool) -> (World, Deps, Actor) {
        let world = seed_world(pool).await;
        seed_workspace_member(pool, world.workspace_id, world.user_id, 15).await;
        seed_project_member(
            pool,
            world.workspace_id,
            world.project_id,
            world.user_id,
            15,
        )
        .await;
        let deps = test_deps(pool.clone());
        let actor = test_actor(world.user_id);
        (world, deps, actor)
    }

    async fn member_pool_world() -> Option<(PgPool, World, Deps, Actor)> {
        let pool = scratch_pool(2).await?;
        let (world, deps, actor) = member_world(&pool).await;
        Some((pool, world, deps, actor))
    }

    fn project_ref<'a>(world: &'a World) -> ProjectRef<'a> {
        ProjectRef::by_id(&world.workspace_slug, world.project_id)
    }

    async fn set_created_at(pool: &PgPool, module_id: Uuid, hours_ago: i32) {
        sqlx::query(
            "UPDATE modules SET created_at = now() - make_interval(hours => $2) WHERE id = $1",
        )
        .bind(module_id)
        .bind(hours_ago)
        .execute(pool)
        .await
        .expect("set module created_at");
    }

    async fn seed_module_member_row(
        pool: &PgPool,
        world: &World,
        module_id: Uuid,
        member_id: Uuid,
        deleted: bool,
    ) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO module_members (id, created_at, updated_at, member_id, module_id, \
             project_id, workspace_id, deleted_at) VALUES ($1, now(), now(), $2, $3, $4, $5, \
             CASE WHEN $6 THEN now() ELSE NULL END)",
        )
        .bind(id)
        .bind(member_id)
        .bind(module_id)
        .bind(world.project_id)
        .bind(world.workspace_id)
        .bind(deleted)
        .execute(pool)
        .await
        .expect("seed module member");
        id
    }

    #[tokio::test]
    async fn web_list_returns_live_annotated_rows_favorite_first() {
        let Some((pool, world, deps, actor)) = member_pool_world().await else {
            return;
        };
        let older = seed_module(&pool, world.workspace_id, world.project_id, "planned").await;
        let newer = seed_module(&pool, world.workspace_id, world.project_id, "planned").await;
        set_created_at(&pool, older, 2).await;
        set_created_at(&pool, newer, 1).await;
        let archived = seed_module(&pool, world.workspace_id, world.project_id, "completed").await;
        sqlx::query("UPDATE modules SET archived_at = now() WHERE id = $1")
            .bind(archived)
            .execute(&pool)
            .await
            .expect("archive module");
        let other_project = seed_second_project(&pool, world.workspace_id).await;
        let foreign = seed_module(&pool, world.workspace_id, other_project, "planned").await;
        seed_favorite(
            &pool,
            world.workspace_id,
            world.project_id,
            "module",
            older,
            actor.user_id,
        )
        .await;

        let grant = authorize(&deps, &actor, project_ref(&world))
            .await
            .expect("member authorized");
        assert_eq!(grant.basis(), GrantBasis::Role);
        let page = list_with_authz(&deps, &grant, &ModuleListQuery::web())
            .await
            .expect("web list loads");
        assert_eq!(page.total_count, 2);
        assert_eq!(page.rows.len(), 2);
        assert_eq!(
            page.rows.iter().map(|row| row.id).collect::<Vec<_>>(),
            vec![older, newer]
        );
        assert!(page
            .rows
            .iter()
            .all(|row| row.id != archived && row.id != foreign));
        let first = &page.rows[0];
        let extras = first.web_extras.as_ref().expect("web extras loaded");
        assert!(extras.is_favorite);
        assert!(first.members.is_none());
        assert_eq!(first.created_by_id, Some(world.user_id));
        assert!(first.deleted_at.is_none());
        let second_extras = page.rows[1].web_extras.as_ref().expect("web extras loaded");
        assert!(!second_extras.is_favorite);
    }

    #[tokio::test]
    async fn v1_list_paginates_and_includes_soft_deleted_members() {
        let Some((pool, world, deps, actor)) = member_pool_world().await else {
            return;
        };
        let older = seed_module(&pool, world.workspace_id, world.project_id, "planned").await;
        let newer = seed_module(&pool, world.workspace_id, world.project_id, "planned").await;
        set_created_at(&pool, older, 2).await;
        set_created_at(&pool, newer, 1).await;
        let member_user = seed_world(&pool).await.user_id;
        seed_module_member_row(&pool, &world, newer, member_user, false).await;
        seed_module_member_row(&pool, &world, newer, member_user, true).await;

        let grant = authorize(&deps, &actor, project_ref(&world))
            .await
            .expect("member authorized");
        let cursor = Cursor::default_for(1);
        let first = list_with_authz(&deps, &grant, &ModuleListQuery::v1(1, cursor))
            .await
            .expect("first page");
        assert_eq!(first.total_count, 2);
        assert_eq!(first.rows.len(), 1);
        assert_eq!(first.rows[0].id, newer);
        assert!(first.has_more);
        let members = first.rows[0].members.as_ref().expect("members loaded");
        assert_eq!(members.len(), 2);
        assert!(members.iter().all(|id| *id == member_user));
        assert!(first.rows[0].web_extras.is_none());

        let second_cursor = Cursor {
            offset: 1,
            ..cursor
        };
        let second = list_with_authz(&deps, &grant, &ModuleListQuery::v1(1, second_cursor))
            .await
            .expect("second page");
        assert_eq!(second.rows.len(), 1);
        assert_eq!(second.rows[0].id, older);
        assert!(!second.has_more);
    }

    #[tokio::test]
    async fn offset_window_errors_map_to_bad_detail() {
        let Some((_pool, world, deps, actor)) = member_pool_world().await else {
            return;
        };
        let grant = authorize(&deps, &actor, project_ref(&world))
            .await
            .expect("member authorized");
        let cursor = Cursor {
            offset: -1,
            ..Cursor::default_for(10)
        };
        let error = list_with_authz(&deps, &grant, &ModuleListQuery::v1(10, cursor))
            .await
            .expect_err("negative offset rejected");
        assert!(matches!(error, ModuleListError::BadDetail(_)), "{error:?}");
    }

    #[tokio::test]
    async fn permission_matrix_matches_action_rule() {
        let Some((pool, world, deps, _owner)) = member_pool_world().await else {
            return;
        };
        let project = project_ref(&world);
        let query = ModuleListQuery::web();

        // Member (15), guest (5), admin (20) project roles all read.
        for role in [5, 15, 20] {
            let user = seed_world(&pool).await.user_id;
            seed_workspace_member(&pool, world.workspace_id, user, 15).await;
            seed_project_member(&pool, world.workspace_id, world.project_id, user, role).await;
            let actor = test_actor(user);
            assert!(
                list(&deps, &actor, project, &query).await.is_ok(),
                "role {role}"
            );
        }

        // Workspace admin holding only the project GUEST role passes
        // through the shared workspace-admin bypass (DR-86 default).
        let ws_admin = seed_world(&pool).await.user_id;
        seed_workspace_member(&pool, world.workspace_id, ws_admin, 20).await;
        seed_project_member(&pool, world.workspace_id, world.project_id, ws_admin, 5).await;
        assert!(list(&deps, &test_actor(ws_admin), project, &query)
            .await
            .is_ok());

        // A workspace admin who is not a project member is denied.
        let detached_admin = seed_world(&pool).await.user_id;
        seed_workspace_member(&pool, world.workspace_id, detached_admin, 20).await;
        let denied = list(&deps, &test_actor(detached_admin), project, &query)
            .await
            .expect_err("detached workspace admin denied");
        assert!(matches!(denied, ModuleListError::Auth(_)));

        // Plain workspace member without a project row is denied.
        let nonmember = seed_world(&pool).await.user_id;
        seed_workspace_member(&pool, world.workspace_id, nonmember, 15).await;
        let denied = list(&deps, &test_actor(nonmember), project, &query)
            .await
            .expect_err("non-member denied");
        assert!(matches!(
            denied,
            ModuleListError::Auth(OpError::Forbidden(ForbidReason::NotMember))
        ));

        // Outsider with no workspace membership is denied.
        let outsider = seed_world(&pool).await.user_id;
        let denied = list(&deps, &test_actor(outsider), project, &query)
            .await
            .expect_err("outsider denied");
        assert!(matches!(
            denied,
            ModuleListError::Auth(OpError::Forbidden(_))
        ));

        // Deactivated user is denied even with a membership row.
        let inactive = seed_world(&pool).await.user_id;
        seed_workspace_member(&pool, world.workspace_id, inactive, 15).await;
        seed_project_member(&pool, world.workspace_id, world.project_id, inactive, 20).await;
        sqlx::query("UPDATE users SET is_active = false WHERE id = $1")
            .bind(inactive)
            .execute(&pool)
            .await
            .expect("deactivate user");
        let denied = list(&deps, &test_actor(inactive), project, &query)
            .await
            .expect_err("inactive denied");
        assert!(matches!(denied, ModuleListError::Auth(_)));

        // Archived project remains readable (DR-89).
        sqlx::query("UPDATE projects SET archived_at = now() WHERE id = $1")
            .bind(world.project_id)
            .execute(&pool)
            .await
            .expect("archive project");
        let member = seed_world(&pool).await.user_id;
        seed_workspace_member(&pool, world.workspace_id, member, 15).await;
        seed_project_member(&pool, world.workspace_id, world.project_id, member, 15).await;
        assert!(list(&deps, &test_actor(member), project, &query)
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn expand_rows_load_project_workspace_and_creator() {
        let Some((pool, world, deps, actor)) = member_pool_world().await else {
            return;
        };
        let module_id = seed_module(&pool, world.workspace_id, world.project_id, "planned").await;
        let grant = authorize(&deps, &actor, project_ref(&world))
            .await
            .expect("member authorized");
        let page = list_with_authz(&deps, &grant, &ModuleListQuery::web())
            .await
            .expect("list loads");
        let row = page
            .rows
            .iter()
            .find(|row| row.id == module_id)
            .expect("module row");
        let need = ModuleExpandNeed {
            project: true,
            workspace: true,
            created_by: true,
            updated_by: false,
        };
        let expanded = load_expansions(&deps, row, need)
            .await
            .expect("expand loads");
        let project = expanded.project.expect("project lite");
        assert_eq!(project.id, world.project_id);
        let workspace = expanded.workspace.expect("workspace lite");
        assert_eq!(workspace.id, world.workspace_id);
        let user = expanded.created_by.expect("creator lite");
        assert_eq!(user.id, world.user_id);
        assert!(expanded.updated_by.is_none());
    }
}
