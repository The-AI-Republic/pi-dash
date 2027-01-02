//! Read loaders for the v1 module serializer's `?expand=` targets: the
//! project/workspace/user lite rows and the asset URLs their avatar and
//! cover fields resolve.

use sea_orm::{ColumnTrait, EntityTrait, FromQueryResult, QueryFilter, QuerySelect};
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use pidash_db::entity::{file_assets, projects, users, workspaces};

use super::{DbError, Error};

/// Requested expansion targets.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ModuleExpandNeed {
    pub project: bool,
    pub workspace: bool,
    pub created_by: bool,
    pub updated_by: bool,
}

impl ModuleExpandNeed {
    pub fn any(self) -> bool {
        self.project || self.workspace || self.created_by || self.updated_by
    }
}

/// `UserLiteSerializer` fields plus the resolved `avatar_url`.
#[derive(Debug, Clone, PartialEq)]
pub struct UserLiteRow {
    pub id: Uuid,
    pub first_name: String,
    pub last_name: String,
    pub email: Option<String>,
    pub avatar: String,
    pub avatar_url: Option<String>,
    pub display_name: String,
}

/// `WorkspaceLiteSerializer` fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceLiteRow {
    pub name: String,
    pub slug: String,
    pub id: Uuid,
}

/// `ProjectLiteSerializer` fields plus the resolved `cover_image_url`.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectLiteRow {
    pub id: Uuid,
    pub identifier: String,
    pub name: String,
    pub cover_image: Option<String>,
    pub icon_prop: Option<Value>,
    pub emoji: Option<String>,
    pub description: String,
    pub is_default: bool,
    pub cover_image_url: Option<String>,
}

/// The loaded expansion rows (each `None` when not requested or missing).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ModuleExpandRows {
    pub project: Option<ProjectLiteRow>,
    pub workspace: Option<WorkspaceLiteRow>,
    pub created_by: Option<UserLiteRow>,
    pub updated_by: Option<UserLiteRow>,
}

#[derive(Debug, FromQueryResult)]
struct FileAssetLookup {
    entity_type: Option<String>,
    workspace_id: Option<Uuid>,
    project_id: Option<Uuid>,
    issue_id: Option<Uuid>,
}

#[derive(Debug, FromQueryResult)]
struct UserLiteData {
    id: Uuid,
    first_name: String,
    last_name: String,
    email: Option<String>,
    avatar: String,
    avatar_asset_id: Option<Uuid>,
    display_name: String,
}

#[derive(Debug, FromQueryResult)]
struct ProjectLiteData {
    id: Uuid,
    identifier: String,
    name: String,
    cover_image: Option<String>,
    cover_image_asset_id: Option<Uuid>,
    icon_prop: Option<Value>,
    emoji: Option<String>,
    description: String,
    is_default: bool,
}

async fn workspace_slug_opt(pool: &PgPool, workspace_id: Uuid) -> Result<Option<String>, Error> {
    let db = pidash_db::pool::sea_orm_connection(pool);
    workspaces::Entity::find()
        .select_only()
        .column(workspaces::Column::Slug)
        .filter(workspaces::Column::Id.eq(workspace_id))
        .into_tuple()
        .one(&db)
        .await
        .map_err(|error| DbError::from_orm("module-expand-workspace", error).into())
}

async fn file_asset_url(pool: &PgPool, asset_id: Uuid) -> Result<Option<String>, Error> {
    let db = pidash_db::pool::sea_orm_connection(pool);
    let row = file_assets::Entity::find()
        .select_only()
        .columns([
            file_assets::Column::EntityType,
            file_assets::Column::WorkspaceId,
            file_assets::Column::ProjectId,
            file_assets::Column::IssueId,
        ])
        .filter(file_assets::Column::Id.eq(asset_id))
        .into_model::<FileAssetLookup>()
        .one(&db)
        .await
        .map_err(|error| DbError::from_orm("module-expand-file-asset", error))?;
    let Some(FileAssetLookup {
        entity_type,
        workspace_id,
        project_id,
        issue_id,
    }) = row
    else {
        return Ok(None);
    };
    match entity_type.as_deref() {
        Some("WORKSPACE_LOGO")
        | Some("USER_AVATAR")
        | Some("USER_COVER")
        | Some("PROJECT_COVER") => Ok(Some(format!("/api/assets/v2/static/{asset_id}/"))),
        Some("ISSUE_ATTACHMENT") => {
            let slug = match workspace_id {
                Some(id) => workspace_slug_opt(pool, id).await?,
                None => None,
            };
            Ok(slug.map(|s| {
                format!(
                    "/api/assets/v2/workspaces/{s}/projects/{}/issues/{}/attachments/{asset_id}/",
                    project_id.map(|v| v.to_string()).unwrap_or_default(),
                    issue_id.map(|v| v.to_string()).unwrap_or_default(),
                )
            }))
        }
        Some("ISSUE_DESCRIPTION")
        | Some("COMMENT_DESCRIPTION")
        | Some("PAGE_DESCRIPTION")
        | Some("DRAFT_ISSUE_DESCRIPTION") => {
            let slug = match workspace_id {
                Some(id) => workspace_slug_opt(pool, id).await?,
                None => None,
            };
            Ok(slug.map(|s| {
                format!(
                    "/api/assets/v2/workspaces/{s}/projects/{}/{asset_id}/",
                    project_id.map(|v| v.to_string()).unwrap_or_default(),
                )
            }))
        }
        _ => Ok(None),
    }
}

async fn load_user_lite(pool: &PgPool, user_id: Uuid) -> Result<Option<UserLiteRow>, Error> {
    let db = pidash_db::pool::sea_orm_connection(pool);
    let row = users::Entity::find()
        .select_only()
        .columns([
            users::Column::Id,
            users::Column::FirstName,
            users::Column::LastName,
            users::Column::Email,
            users::Column::Avatar,
            users::Column::AvatarAssetId,
            users::Column::DisplayName,
        ])
        .filter(users::Column::Id.eq(user_id))
        .into_model::<UserLiteData>()
        .one(&db)
        .await
        .map_err(|error| DbError::from_orm("module-expand-user", error))?;
    let Some(row) = row else {
        return Ok(None);
    };
    let avatar_url = match row.avatar_asset_id {
        Some(asset_id) => file_asset_url(pool, asset_id).await?,
        None if row.avatar.is_empty() => None,
        None => Some(row.avatar.clone()),
    };
    Ok(Some(UserLiteRow {
        id: row.id,
        first_name: row.first_name,
        last_name: row.last_name,
        email: row.email,
        avatar: row.avatar,
        avatar_url,
        display_name: row.display_name,
    }))
}

async fn load_workspace_lite(
    pool: &PgPool,
    workspace_id: Uuid,
) -> Result<Option<WorkspaceLiteRow>, Error> {
    let db = pidash_db::pool::sea_orm_connection(pool);
    let row: Option<(String, String, Uuid)> = workspaces::Entity::find()
        .select_only()
        .columns([
            workspaces::Column::Name,
            workspaces::Column::Slug,
            workspaces::Column::Id,
        ])
        .filter(workspaces::Column::Id.eq(workspace_id))
        .into_tuple()
        .one(&db)
        .await
        .map_err(|error| DbError::from_orm("module-expand-workspace-lite", error))?;
    Ok(row.map(|(name, slug, id)| WorkspaceLiteRow { name, slug, id }))
}

async fn load_project_lite(
    pool: &PgPool,
    project_id: Uuid,
) -> Result<Option<ProjectLiteRow>, Error> {
    let db = pidash_db::pool::sea_orm_connection(pool);
    let row = projects::Entity::find()
        .select_only()
        .columns([
            projects::Column::Id,
            projects::Column::Identifier,
            projects::Column::Name,
            projects::Column::CoverImage,
            projects::Column::CoverImageAssetId,
            projects::Column::IconProp,
            projects::Column::Emoji,
            projects::Column::Description,
            projects::Column::IsDefault,
        ])
        .filter(projects::Column::Id.eq(project_id))
        .into_model::<ProjectLiteData>()
        .one(&db)
        .await
        .map_err(|error| DbError::from_orm("module-expand-project", error))?;
    let Some(row) = row else {
        return Ok(None);
    };
    let cover_image_url = match row.cover_image_asset_id {
        Some(asset_id) => file_asset_url(pool, asset_id).await?,
        None => None,
    };
    Ok(Some(ProjectLiteRow {
        id: row.id,
        identifier: row.identifier,
        name: row.name,
        cover_image: row.cover_image,
        icon_prop: row.icon_prop,
        emoji: row.emoji,
        description: row.description,
        is_default: row.is_default,
        cover_image_url,
    }))
}

/// Load the requested expansion rows for one module.
pub async fn load_module_expand_rows(
    pool: &PgPool,
    project_id: Uuid,
    workspace_id: Uuid,
    created_by: Option<Uuid>,
    updated_by: Option<Uuid>,
    need: ModuleExpandNeed,
) -> Result<ModuleExpandRows, Error> {
    let project = if need.project {
        load_project_lite(pool, project_id).await?
    } else {
        None
    };
    let workspace = if need.workspace {
        load_workspace_lite(pool, workspace_id).await?
    } else {
        None
    };
    let created = if need.created_by {
        match created_by {
            Some(id) => load_user_lite(pool, id).await?,
            None => None,
        }
    } else {
        None
    };
    let updated = if need.updated_by {
        match updated_by {
            Some(id) => load_user_lite(pool, id).await?,
            None => None,
        }
    } else {
        None
    };
    Ok(ModuleExpandRows {
        project,
        workspace,
        created_by: created,
        updated_by: updated,
    })
}
