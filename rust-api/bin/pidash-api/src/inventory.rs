//! Route + job inventory for parity checks (PIDASHCONV-820).
//!
//! [`ROUTES`] is the claimed router inventory: every path the Rust app
//! registers, with the methods it owns and the methods it proxies, per
//! route group. [`TASKS`] is the claimed worker registry: every task
//! name the Rust worker owns. `routes --json` / `jobs
//! --json` print them; the parity checker
//! (`rust-api/contract-tests/parity/`) diffs them against Django.
//!
//! Truthfulness is pinned, not trusted: the pin tests below probe every
//! [`ROUTES`] row against the real router (all flags on, dead
//! upstream) — owned methods must serve, proxied methods must 502,
//! unlisted methods must 405 — and the mirror test rebuilds the worker
//! registry exactly like the worker builder and compares it against [`TASKS`].
//! Any router or registry drift fails `cargo test` here first.

#[cfg(test)]
use pidash_api::{build_router_with_overlay, AppState, EdgeFlags, EdgeHandle, Overlay, Prefix};
use pidash_jobs::{default_schedule, BeatEntry, Cadence};

/// Tracked HTTP methods, the same set the parity checker diffs.
#[cfg(test)]
pub const TRACKED_METHODS: &[&str] = &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];

/// One registered route: the group that serves it (an [`Overlay`]
/// group name; `foundation` is the ungrouped `/healthz`), the exact
/// axum path, and the methods Rust owns vs explicitly proxies. A
/// tracked method in neither list must 405 from axum.
pub struct RouteRow {
    pub group: &'static str,
    pub path: &'static str,
    pub owned: &'static [&'static str],
    pub proxied: &'static [&'static str],
}

/// Route groups in [`Prefix`] order, with their URL prefix (informational).
pub const GROUPS: &[(&str, &str)] = &[
    ("web", ""),
    ("app", "api/"),
    ("assistant", "api/"),
    ("loop", "api/"),
    ("prompting", "api/"),
    ("space", "api/public/"),
    ("license", "api/instances/"),
    ("runner_web", "api/runners/"),
    ("api_v1", "api/v1/"),
    ("runner", "api/v1/runner/"),
    ("auth", "auth/"),
    ("foundation", "(ungrouped)"),
];

/// The claimed router inventory, grouped and path-sorted.
pub const ROUTES: &[RouteRow] = &[
    // Provenance: each row was measured against the real router
    // (all flags on, stub upstream) and spot-checked against the
    // registering source; `pin_routes_match_router` below re-probes
    // every row on each `cargo test` run, so drift fails here first.
    RouteRow { group: "web", path: "/",
        owned: &["GET", "HEAD"], proxied: &["POST", "PUT", "PATCH", "DELETE", "OPTIONS"] },
    RouteRow { group: "web", path: "/robots.txt",
        owned: &["GET", "HEAD"], proxied: &["POST", "PUT", "PATCH", "DELETE", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/assets/v2/static/{asset_id}/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/assets/v2/user-assets/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/assets/v2/user-assets/{asset_id}/",
        owned: &["PATCH", "DELETE"], proxied: &["GET", "POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/assets/v2/workspaces/{slug}/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/assets/v2/workspaces/{slug}/check/{asset_id}/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/assets/v2/workspaces/{slug}/download/{asset_id}/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/assets/v2/workspaces/{slug}/duplicate-assets/{asset_id}/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/assets/v2/workspaces/{slug}/projects/{project_id}/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/assets/v2/workspaces/{slug}/projects/{project_id}/download/{asset_id}/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/assets/v2/workspaces/{slug}/projects/{project_id}/issues/{issue_id}/attachments/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/assets/v2/workspaces/{slug}/projects/{project_id}/issues/{issue_id}/attachments/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/assets/v2/workspaces/{slug}/projects/{project_id}/{entity_id}/bulk/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/assets/v2/workspaces/{slug}/projects/{project_id}/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/assets/v2/workspaces/{slug}/restore/{asset_id}/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/assets/v2/workspaces/{slug}/{asset_id}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/integrations/github/app/callback/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/integrations/github/app/webhook/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/schema",
        owned: &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"], proxied: &[] },
    RouteRow { group: "app", path: "/api/schema/",
        owned: &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD"], proxied: &["OPTIONS"] },
    RouteRow { group: "app", path: "/api/schema/redoc/",
        owned: &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD"], proxied: &["OPTIONS"] },
    RouteRow { group: "app", path: "/api/schema/swagger-ui/",
        owned: &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD"], proxied: &["OPTIONS"] },
    RouteRow { group: "app", path: "/api/timezones/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/unsplash/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/users/api-tokens/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/users/api-tokens/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/users/file-assets/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/users/file-assets/{asset_key}/",
        owned: &["GET", "DELETE"], proxied: &["POST", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/users/last-visited-workspace/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/users/me/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/users/me/accounts/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/users/me/accounts/{pk}/",
        owned: &["GET", "DELETE"], proxied: &["POST", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/users/me/activities/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/users/me/email/",
        owned: &["PATCH"], proxied: &["GET", "POST", "PUT", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/users/me/email/generate-code/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/users/me/instance-admin/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/users/me/integrations/github/app/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/users/me/integrations/github/app/install/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/users/me/integrations/github/app/refresh/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/users/me/notification-preferences/",
        owned: &["GET", "PATCH"], proxied: &["POST", "PUT", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/users/me/onboard/",
        owned: &["PATCH"], proxied: &["GET", "POST", "PUT", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/users/me/profile/",
        owned: &["GET", "PATCH"], proxied: &["POST", "PUT", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/users/me/settings/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/users/me/tour-completed/",
        owned: &["PATCH"], proxied: &["GET", "POST", "PUT", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/users/me/workspaces/",
        owned: &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD"], proxied: &["OPTIONS"] },
    RouteRow { group: "app", path: "/api/users/me/workspaces/invitations/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/users/me/workspaces/join-requests/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/users/me/workspaces/{slug}/activity-graph/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/users/me/workspaces/{slug}/dashboard/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/users/me/workspaces/{slug}/issues-completed-graph/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/users/me/workspaces/{slug}/project-roles/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/users/me/workspaces/{slug}/projects/invitations/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/users/session/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspace-slug-check/",
        owned: &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD"], proxied: &["OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/",
        owned: &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD"], proxied: &["OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/file-assets/{workspace_id}/{asset_key}/",
        owned: &["GET", "DELETE"], proxied: &["POST", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/file-assets/{workspace_id}/{asset_key}/restore/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/",
        owned: &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD"], proxied: &["OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/advance-analytics-charts/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/advance-analytics-stats/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/advance-analytics/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/ai-assistant/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/analytic-view/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/analytic-view/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/analytics/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/cycles/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/default-analytics/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/draft-issues/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/draft-issues/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/draft-to-issue/{draft_id}/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/entity-search/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/estimates/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/export-analytics/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/export-issues/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/file-assets/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/home-preferences/",
        owned: &["GET", "PATCH"], proxied: &["POST", "PUT", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/home-preferences/{key}/",
        owned: &["GET", "PATCH"], proxied: &["POST", "PUT", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/integrations/git/accounts/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/integrations/git/accounts/{account_id}/",
        owned: &["GET", "DELETE"], proxied: &["POST", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/integrations/git/accounts/{account_id}/repos/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/integrations/git/providers/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/integrations/github/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/integrations/github/connect/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/integrations/github/disconnect/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/integrations/github/repos/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/invitations/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/invitations/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/invitations/{pk}/join/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/issues/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/join-requests/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/join-requests/{pk}/approve/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/join-requests/{pk}/deny/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/labels/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/members/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/members/leave/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/members/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/modules/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/project-identifiers/",
        owned: &["GET", "DELETE"], proxied: &["POST", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/project-members/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/project-stats/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/details/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{pk}/",
        owned: &["GET", "PUT", "PATCH", "DELETE"], proxied: &["POST", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/advance-analytics-charts/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/advance-analytics-stats/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/advance-analytics/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/ai-assistant/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/archive/",
        owned: &["POST", "DELETE"], proxied: &["GET", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/archived-cycles/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/archived-cycles/{pk}/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/archived-issues/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/archived-modules/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/archived-modules/{pk}/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/bulk-archive-issues/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/bulk-create-labels/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/bulk-delete-issues/",
        owned: &["DELETE"], proxied: &["GET", "POST", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    // Bulk operation/subscribe (app_issues::handlers_bulk; NEWPIDASH-31).
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/bulk-operation-issues/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/bulk-subscribe-issues/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/comments/{comment_id}/reactions/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/comments/{comment_id}/reactions/{reaction_code}/",
        owned: &["DELETE"], proxied: &["GET", "POST", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/cycles/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/cycles/date-check/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/cycles/{cycle_id}/analytics/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/cycles/{cycle_id}/archive/",
        owned: &["POST", "DELETE"], proxied: &["GET", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/cycles/{cycle_id}/cycle-issues/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/cycles/{cycle_id}/cycle-issues/{issue_id}/",
        owned: &["GET", "DELETE"], proxied: &["POST", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/cycles/{cycle_id}/progress/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/cycles/{cycle_id}/transfer-issues/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/cycles/{cycle_id}/user-properties/",
        owned: &["GET", "PATCH"], proxied: &["POST", "PUT", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/cycles/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/deleted-issues/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    // Epics collection/detail (app_issues::handlers_core) + epic work
    // items (app_issues::handlers_reads; NEWPIDASH-31).
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/epics/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/epics/{epic_id}/issues/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/epics/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/estimates/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/estimates/{estimate_id}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/estimates/{estimate_id}/estimate-points/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/estimates/{estimate_id}/estimate-points/{estimate_point_id}/",
        owned: &["PATCH", "DELETE"], proxied: &["GET", "POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/favorite-pages/{page_id}/",
        owned: &["POST", "DELETE"], proxied: &["GET", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/github/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/github/bind/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/inbox-issues/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/inbox-issues/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/inboxes/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/inboxes/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/intake-issues/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/intake-issues/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/intake-state/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/intake-work-items/{work_item_id}/description-versions/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/intake-work-items/{work_item_id}/description-versions/{pk}/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/intakes/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/intakes/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/invitations/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/invitations/{pk}/",
        owned: &["GET", "DELETE"], proxied: &["POST", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/issue-dates/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/issue-labels/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/issue-labels/{pk}/",
        owned: &["GET", "PUT", "PATCH", "DELETE"], proxied: &["POST", "HEAD", "OPTIONS"] },
    // Project issue types (app_issues::handlers_issue_types; NEWPIDASH-31).
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/issue-types/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/issues-detail/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/issues/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/issues/list/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/issues/{issue_id}/code-reviews/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/issues/{issue_id}/code-reviews/{pk}/",
        owned: &["DELETE"], proxied: &["GET", "POST", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/issues/{issue_id}/comments/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/issues/{issue_id}/comments/{pk}/",
        owned: &["GET", "PUT", "PATCH", "DELETE"], proxied: &["POST", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/issues/{issue_id}/github-pull-requests/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/issues/{issue_id}/github-pull-requests/{pk}/",
        owned: &["DELETE"], proxied: &["GET", "POST", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/issues/{issue_id}/history/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/issues/{issue_id}/issue-attachments/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/issues/{issue_id}/issue-attachments/{pk}/",
        owned: &["DELETE"], proxied: &["GET", "POST", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/issues/{issue_id}/issue-links/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/issues/{issue_id}/issue-links/{pk}/",
        owned: &["GET", "PUT", "PATCH", "DELETE"], proxied: &["POST", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/issues/{issue_id}/issue-relation/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/issues/{issue_id}/issue-subscribers/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/issues/{issue_id}/issue-subscribers/{subscriber_id}/",
        owned: &["DELETE"], proxied: &["GET", "POST", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/issues/{issue_id}/meta/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/issues/{issue_id}/modules/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/issues/{issue_id}/reactions/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/issues/{issue_id}/reactions/{reaction_code}/",
        owned: &["DELETE"], proxied: &["GET", "POST", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/issues/{issue_id}/remove-relation/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/issues/{issue_id}/sub-issues/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/issues/{issue_id}/subscribe/",
        owned: &["GET", "POST", "DELETE"], proxied: &["PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/issues/{issue_id}/versions/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/issues/{issue_id}/versions/{pk}/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    // Issue worklogs (app_issues::handlers_engage; NEWPIDASH-31).
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/issues/{issue_id}/worklogs/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/issues/{issue_id}/worklogs/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/issues/{pk}/",
        owned: &["GET", "PUT", "PATCH", "DELETE"], proxied: &["POST", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/issues/{pk}/archive/",
        owned: &["GET", "POST", "DELETE"], proxied: &["PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/join/{pk}/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/members/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/members/leave/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/members/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/modules/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/modules/{module_id}/archive/",
        owned: &["GET", "POST", "DELETE"], proxied: &["PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/modules/{module_id}/issues/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/modules/{module_id}/issues/{issue_id}/",
        owned: &["DELETE"], proxied: &["GET", "POST", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/modules/{module_id}/module-links/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/modules/{module_id}/module-links/{pk}/",
        owned: &["GET", "PUT", "PATCH", "DELETE"], proxied: &["POST", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/modules/{module_id}/user-properties/",
        owned: &["GET", "PATCH"], proxied: &["POST", "PUT", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/modules/{pk}/",
        owned: &["GET", "PUT", "PATCH", "DELETE"], proxied: &["POST", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/pages-summary/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/pages/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/pages/{page_id}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/pages/{page_id}/access/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/pages/{page_id}/archive/",
        owned: &["POST", "DELETE"], proxied: &["GET", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/pages/{page_id}/description/",
        owned: &["GET", "PATCH"], proxied: &["POST", "PUT", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/pages/{page_id}/duplicate/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/pages/{page_id}/lock/",
        owned: &["POST", "DELETE"], proxied: &["GET", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/pages/{page_id}/move/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/pages/{page_id}/versions/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/pages/{page_id}/versions/{pk}/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/preferences/member/{member_id}/",
        owned: &["GET", "PATCH"], proxied: &["POST", "PUT", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/project-deploy-boards/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/project-deploy-boards/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/project-estimates/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/project-members/me/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/project-views/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/repository/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/repository/bind/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/scheduler-bindings/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/scheduler-bindings/occurrences/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/scheduler-bindings/{binding_id}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/scheduler-bindings/{binding_id}/runs/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/search-issues/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/states/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/states/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/states/{pk}/mark-default/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/user-favorite-cycles/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/user-favorite-cycles/{cycle_id}/",
        owned: &["DELETE"], proxied: &["GET", "POST", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/user-favorite-modules/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/user-favorite-modules/{module_id}/",
        owned: &["DELETE"], proxied: &["GET", "POST", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/user-favorite-views/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/user-favorite-views/{view_id}/",
        owned: &["DELETE"], proxied: &["GET", "POST", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/user-properties/",
        owned: &["GET", "PATCH"], proxied: &["POST", "PUT", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/v2/issues/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/views/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/views/{pk}/",
        owned: &["GET", "PUT", "PATCH", "DELETE"], proxied: &["POST", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/work-items/{pk}/move/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/work-items/{work_item_id}/description-versions/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/projects/{project_id}/work-items/{work_item_id}/description-versions/{pk}/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/quick-links/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/quick-links/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/recent-visits/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/saved-analytic-view/{analytic_id}/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/schedulers/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/schedulers/{scheduler_id}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/search/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/sidebar-preferences/",
        owned: &["GET", "PATCH"], proxied: &["POST", "PUT", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/states/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/stickies/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/stickies/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/user-activity/{user_id}/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/user-activity/{user_id}/export/",
        owned: &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD"], proxied: &["OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/user-favorite-projects/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/user-favorite-projects/{project_id}/",
        owned: &["DELETE"], proxied: &["GET", "POST", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/user-favorites/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/user-favorites/{favorite_id}/",
        owned: &["PATCH", "DELETE"], proxied: &["GET", "POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/user-favorites/{favorite_id}/group/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/user-issues/{user_id}/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/user-profile/{user_id}/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/user-properties/",
        owned: &["GET", "PATCH"], proxied: &["POST", "PUT", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/user-stats/{user_id}/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/users/notifications/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/users/notifications/mark-all-read/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/users/notifications/unread/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/users/notifications/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/users/notifications/{pk}/archive/",
        owned: &["POST", "DELETE"], proxied: &["GET", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/users/notifications/{pk}/read/",
        owned: &["POST", "DELETE"], proxied: &["GET", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/views/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/views/{pk}/",
        owned: &["GET", "PUT", "PATCH", "DELETE"], proxied: &["POST", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/webhook-logs/{webhook_id}/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/webhooks/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/webhooks/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/webhooks/{pk}/regenerate/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/work-items/{tail}/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/workspace-members/me/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/workspace-themes/",
        owned: &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD"], proxied: &["OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/workspace-themes/{pk}/",
        owned: &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD"], proxied: &["OPTIONS"] },
    RouteRow { group: "app", path: "/api/workspaces/{slug}/workspace-views/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "assistant", path: "/api/users/me/ai-assistant/agent-profile/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "assistant", path: "/api/users/me/ai-assistant/agent-token/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "assistant", path: "/api/users/me/ai-assistant/config/",
        owned: &["GET", "PUT", "DELETE"], proxied: &["POST", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "assistant", path: "/api/users/me/ai-assistant/config/test/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "assistant", path: "/api/users/me/ai-assistant/mcp-servers/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "assistant", path: "/api/users/me/ai-assistant/mcp-servers/{server_id}/",
        owned: &["PATCH", "DELETE"], proxied: &["GET", "POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "assistant", path: "/api/users/me/ai-assistant/stt-config/",
        owned: &["GET", "PUT", "DELETE"], proxied: &["POST", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "assistant", path: "/api/users/me/ai-assistant/stt-config/test/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "assistant", path: "/api/users/me/ai-assistant/transcribe/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "assistant", path: "/api/workspaces/{slug}/ai-assistant/generate-title/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "assistant", path: "/api/workspaces/{slug}/ai-assistant/threads/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "assistant", path: "/api/workspaces/{slug}/ai-assistant/threads/{thread_id}/",
        owned: &["PATCH", "DELETE"], proxied: &["GET", "POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "assistant", path: "/api/workspaces/{slug}/ai-assistant/threads/{thread_id}/cancel/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "assistant", path: "/api/workspaces/{slug}/ai-assistant/threads/{thread_id}/events/",
        owned: &["GET", "HEAD"], proxied: &["POST", "PUT", "PATCH", "DELETE", "OPTIONS"] },
    RouteRow { group: "assistant", path: "/api/workspaces/{slug}/ai-assistant/threads/{thread_id}/messages/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "loop", path: "/api/users/me/auto-pm/",
        owned: &["GET", "PATCH"], proxied: &["POST", "PUT", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "loop", path: "/api/users/me/auto-pm/jobs/{slug}/",
        owned: &["PATCH"], proxied: &["GET", "POST", "PUT", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "prompting", path: "/api/workspaces/{slug}/prompt-sections",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "prompting", path: "/api/workspaces/{slug}/prompt-sections/{section_key}",
        owned: &["PUT", "DELETE"], proxied: &["GET", "POST", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "prompting", path: "/api/workspaces/{slug}/prompts/{kind}/compiled",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "prompting", path: "/api/workspaces/{slug}/prompts/{kind}/preview",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "space", path: "/api/public/anchor/{anchor}/comments/{comment_id}/reactions/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "space", path: "/api/public/anchor/{anchor}/comments/{comment_id}/reactions/{reaction_code}/",
        owned: &["DELETE"], proxied: &["GET", "POST", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "space", path: "/api/public/anchor/{anchor}/cycles/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "space", path: "/api/public/anchor/{anchor}/intakes/{intake_id}/inbox-issues/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "space", path: "/api/public/anchor/{anchor}/intakes/{intake_id}/intake-issues/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "space", path: "/api/public/anchor/{anchor}/intakes/{intake_id}/intake-issues/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "space", path: "/api/public/anchor/{anchor}/issues/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "space", path: "/api/public/anchor/{anchor}/issues/{issue_id}/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "space", path: "/api/public/anchor/{anchor}/issues/{issue_id}/comments/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "space", path: "/api/public/anchor/{anchor}/issues/{issue_id}/comments/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "space", path: "/api/public/anchor/{anchor}/issues/{issue_id}/reactions/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "space", path: "/api/public/anchor/{anchor}/issues/{issue_id}/reactions/{reaction_code}/",
        owned: &["DELETE"], proxied: &["GET", "POST", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "space", path: "/api/public/anchor/{anchor}/issues/{issue_id}/votes/",
        owned: &["GET", "POST", "DELETE"], proxied: &["PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "space", path: "/api/public/anchor/{anchor}/labels/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "space", path: "/api/public/anchor/{anchor}/members/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "space", path: "/api/public/anchor/{anchor}/meta/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "space", path: "/api/public/anchor/{anchor}/modules/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "space", path: "/api/public/anchor/{anchor}/settings/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "space", path: "/api/public/anchor/{anchor}/states/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "space", path: "/api/public/assets/v2/anchor/{anchor}/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "space", path: "/api/public/assets/v2/anchor/{anchor}/restore/{pk}/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "space", path: "/api/public/assets/v2/anchor/{anchor}/{entity_id}/bulk/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "space", path: "/api/public/assets/v2/anchor/{anchor}/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "space", path: "/api/public/workspaces/{slug}/project-boards/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "space", path: "/api/public/workspaces/{slug}/projects/{project_id}/anchor/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "license", path: "/api/instances/",
        owned: &["GET", "PATCH"], proxied: &["POST", "PUT", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "license", path: "/api/instances/admins/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "license", path: "/api/instances/admins/me/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "license", path: "/api/instances/admins/session/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "license", path: "/api/instances/admins/sign-in/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "license", path: "/api/instances/admins/sign-out/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "license", path: "/api/instances/admins/sign-up-screen-visited/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "license", path: "/api/instances/admins/sign-up/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "license", path: "/api/instances/admins/{pk}/",
        owned: &["DELETE"], proxied: &["GET", "POST", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "license", path: "/api/instances/configurations/",
        owned: &["GET", "PATCH"], proxied: &["POST", "PUT", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "license", path: "/api/instances/configurations/disable-email-feature/",
        owned: &["DELETE"], proxied: &["GET", "POST", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "license", path: "/api/instances/email-credentials-check/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "license", path: "/api/instances/loop/jobs/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "license", path: "/api/instances/loop/jobs/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "license", path: "/api/instances/loop/jobs/{pk}/targets/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "license", path: "/api/instances/workspace-slug-check/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "license", path: "/api/instances/workspaces/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner_web", path: "/api/runners/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner_web", path: "/api/runners/approvals/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner_web", path: "/api/runners/approvals/{approval_id}/decide/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner_web", path: "/api/runners/chat/approvals/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner_web", path: "/api/runners/chat/approvals/{approval_id}/decide/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner_web", path: "/api/runners/chat/sessions/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner_web", path: "/api/runners/chat/sessions/{session_id}/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner_web", path: "/api/runners/chat/sessions/{session_id}/cancel/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner_web", path: "/api/runners/chat/sessions/{session_id}/close/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner_web", path: "/api/runners/chat/sessions/{session_id}/events/",
        owned: &["GET", "HEAD"], proxied: &["POST", "PUT", "PATCH", "DELETE", "OPTIONS"] },
    RouteRow { group: "runner_web", path: "/api/runners/chat/sessions/{session_id}/messages/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner_web", path: "/api/runners/chat/sessions/{session_id}/warm/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner_web", path: "/api/runners/dev-machines/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner_web", path: "/api/runners/dev-machines/{machine_id}/",
        owned: &["DELETE", "PATCH"], proxied: &["GET", "POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner_web", path: "/api/runners/dev-machines/{machine_id}/create-runner/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner_web", path: "/api/runners/dev-machines/{machine_id}/create-runner/{request_id}/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner_web", path: "/api/runners/dev-machines/{machine_id}/revoke/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner_web", path: "/api/runners/dev-machines/{machine_id}/rotate/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner_web", path: "/api/runners/invites/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner_web", path: "/api/runners/machine-tokens/{workspace_id}/tickets/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner_web", path: "/api/runners/pods/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner_web", path: "/api/runners/pods/{pod_id}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner_web", path: "/api/runners/projects/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner_web", path: "/api/runners/re-tick/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner_web", path: "/api/runners/runs/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner_web", path: "/api/runners/runs/{run_id}/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner_web", path: "/api/runners/runs/{run_id}/cancel/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner_web", path: "/api/runners/runs/{run_id}/release-pin/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner_web", path: "/api/runners/{runner_id}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    // Operator pause/resume (port 09738d222): POST owned, HEAD falls
    // through to the GET proxy arm (NEWPIDASH-31).
    RouteRow { group: "runner_web", path: "/api/runners/{runner_id}/pause/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    // Runner reconfigure (edit working dir / agent / model through the
    // machine control channel): POST + status GET, Rust-only.
    RouteRow { group: "runner_web", path: "/api/runners/{runner_id}/reconfigure/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner_web", path: "/api/runners/{runner_id}/reconfigure/{request_id}/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner_web", path: "/api/runners/{runner_id}/resume/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner_web", path: "/api/runners/{runner_id}/revive/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner_web", path: "/api/runners/{runner_id}/revoke/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    // First-run sample ticket (PDASHOSS01-395): POST owned.
    RouteRow { group: "runner_web", path: "/api/runners/{runner_id}/sample/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/assets/user-assets/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/assets/user-assets/server/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/assets/user-assets/{asset_id}/",
        owned: &["PATCH", "DELETE"], proxied: &["GET", "POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/assets/user-assets/{asset_id}/server/",
        owned: &["PATCH", "DELETE"], proxied: &["GET", "POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/auth/desktop-handoff/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/auth/desktop-handoff/redeem/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/auth/device/approve/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/auth/device/start/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/auth/device/token/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/auth/machine-token/",
        owned: &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD"], proxied: &["OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/auth/revoke/",
        owned: &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD"], proxied: &["OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/auth/workspaces/",
        owned: &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD"], proxied: &["OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/runners/{runner_id}/",
        owned: &["DELETE"], proxied: &["GET", "POST", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/users/me/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    // DRF router artifacts (PIDASHCONV-828 G3/G5): the api-root index and
    // `.{format}` suffix variants Django's DefaultRouter generates. Rust
    // proxies every method (api-root + list suffixes via the edge fallback,
    // detail suffixes via the dotted-pk proxy in the detail handlers).
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/",
        owned: &[], proxied: &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/agent-runs/{run_id}/yield/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/assets/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/assets/{asset_id}/",
        owned: &["GET", "PATCH"], proxied: &["POST", "PUT", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/invitations.{format}/?",
        owned: &[], proxied: &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/invitations/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/invitations/{pk}.{format}/?",
        owned: &[], proxied: &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/invitations/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/issues/search/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/issues/{segment}/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/members/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/archive/",
        owned: &["POST", "DELETE"], proxied: &["GET", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/archived-cycles/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/archived-cycles/{pk}/unarchive/",
        owned: &["DELETE"], proxied: &["GET", "POST", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/archived-modules/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/archived-modules/{pk}/unarchive/",
        owned: &["DELETE"], proxied: &["GET", "POST", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/cycles/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/cycles/{cycle_id}/cycle-issues/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/cycles/{cycle_id}/cycle-issues/{issue_id}/",
        owned: &["GET", "DELETE"], proxied: &["POST", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/cycles/{cycle_id}/transfer-issues/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/cycles/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/cycles/{pk}/archive/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/intake-issues/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/intake-issues/{issue_id}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/issues/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/issues/{issue_id}/activities/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/issues/{issue_id}/activities/{pk}/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/issues/{issue_id}/comments/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/issues/{issue_id}/comments/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/issues/{issue_id}/issue-attachments/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/issues/{issue_id}/issue-attachments/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/issues/{issue_id}/links/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/issues/{issue_id}/links/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/issues/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/labels/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/labels/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/members/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/members/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/modules/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/modules/{module_id}/module-issues/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/modules/{module_id}/module-issues/{issue_id}/",
        owned: &["DELETE"], proxied: &["GET", "POST", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/modules/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/modules/{pk}/archive/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/pages/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/pages/{page_id}/",
        owned: &["GET", "PATCH"], proxied: &["POST", "PUT", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/pages/{page_id}/archive/",
        owned: &["POST", "DELETE"], proxied: &["GET", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/pages/{page_id}/move/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/project-members/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/project-members/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/schedulers/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/schedulers/{scheduler_id}/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    // v1 scheduler writes (PDASHOSS01-318, f0fde5a53): owned methods serve
    // from v1_schedulers::writes, everything else proxies via the
    // MethodRouter fallback (NEWPIDASH-31).
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/schedulers/{scheduler_id}/binding/",
        owned: &["PATCH", "DELETE"], proxied: &["GET", "POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/schedulers/{scheduler_id}/run-now/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/schedulers/{scheduler_id}/runs/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/states/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/states/{state_id}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/summary/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/work-items/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/work-items/{issue_id}/activities/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/work-items/{issue_id}/activities/{pk}/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/work-items/{issue_id}/attachments/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/work-items/{issue_id}/attachments/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/work-items/{issue_id}/code-reviews/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/work-items/{issue_id}/code-reviews/{pk}/",
        owned: &["DELETE"], proxied: &["GET", "POST", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/work-items/{issue_id}/comments/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/work-items/{issue_id}/comments/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/work-items/{issue_id}/github/pull-requests/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/work-items/{issue_id}/github/pull-requests/{pk}/",
        owned: &["DELETE"], proxied: &["GET", "POST", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/work-items/{issue_id}/links/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/work-items/{issue_id}/links/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/work-items/{issue_id}/relations/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/work-items/{issue_id}/relations/grouped/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/work-items/{issue_id}/relations/relate/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/work-items/{issue_id}/relations/unrelate/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/work-items/{issue_id}/tree/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/work-items/{issue_id}/workpad/",
        owned: &["GET", "PATCH"], proxied: &["POST", "PUT", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/work-items/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/work-items/{pk}/move/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/work-items/{pk}/re-tick/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/work-items/{pk}/run-ai/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/projects/{project_id}/work-items/{pk}/wait/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/runners/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/schedulers/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    // v1 scheduler definition write (PDASHOSS01-318, f0fde5a53; NEWPIDASH-31).
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/schedulers/{scheduler_id}/",
        owned: &["PATCH", "DELETE"], proxied: &["GET", "POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/stickies.{format}/?",
        owned: &[], proxied: &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/stickies/",
        owned: &["GET", "POST"], proxied: &["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/stickies/{pk}.{format}/?",
        owned: &[], proxied: &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/stickies/{pk}/",
        owned: &["GET", "PATCH", "DELETE"], proxied: &["POST", "PUT", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/work-items/search/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/work-items/search/advanced/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/work-items/{segment}/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "api_v1", path: "/api/v1/workspaces/{slug}/{format}",
        owned: &[], proxied: &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/chat/sessions/{session_id}/approvals/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/chat/sessions/{session_id}/closed/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/chat/sessions/{session_id}/events/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/chat/sessions/{session_id}/failed/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/chat/sessions/{session_id}/messages/{message_id}/complete/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/chat/sessions/{session_id}/messages/{message_id}/started/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/chat/sessions/{session_id}/started/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/dev-machines/desktop-enroll/",
        owned: &["POST", "DELETE"], proxied: &["GET", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/dev-machines/{dev_machine_id}/",
        owned: &["GET", "PATCH"], proxied: &["POST", "PUT", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/dev-machines/{dev_machine_id}/commands/{request_id}/result/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/dev-machines/{dev_machine_id}/merge-into/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/dev-machines/{dev_machine_id}/replace-candidates/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/dev-machines/{dev_machine_id}/sessions/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/dev-machines/{dev_machine_id}/sessions/{sid}/",
        owned: &["DELETE"], proxied: &["GET", "POST", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/dev-machines/{dev_machine_id}/sessions/{sid}/poll",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/engine/credential/revoke/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/engine/model-token/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/engine/profile/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/health/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/machine-tokens/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/metrics/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/projects/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/runners/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/runners/enroll/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/runners/{runner_id}/",
        owned: &["DELETE"], proxied: &["GET", "POST", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/runners/{runner_id}/refresh/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/runners/{runner_id}/sessions/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/runners/{runner_id}/sessions/{sid}/",
        owned: &["DELETE"], proxied: &["GET", "POST", "PUT", "PATCH", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/runners/{runner_id}/sessions/{sid}/poll",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/runs/{run_id}/accept/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/runs/{run_id}/approvals/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/runs/{run_id}/awaiting-reauth/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/runs/{run_id}/cancelled/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/runs/{run_id}/complete/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/runs/{run_id}/events/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/runs/{run_id}/fail/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/runs/{run_id}/pause/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/runs/{run_id}/queued/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/runs/{run_id}/resumed/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/runs/{run_id}/started/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "runner", path: "/api/v1/runner/runs/{run_id}/stream/upgrade/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "auth", path: "/auth/change-password/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "auth", path: "/auth/desktop-handoff/redeem/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "auth", path: "/auth/email-check/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "auth", path: "/auth/forgot-password/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "auth", path: "/auth/get-csrf-token/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "auth", path: "/auth/gitea/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "auth", path: "/auth/gitea/callback/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "auth", path: "/auth/github/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "auth", path: "/auth/github/callback/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "auth", path: "/auth/gitlab/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "auth", path: "/auth/gitlab/callback/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "auth", path: "/auth/google/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "auth", path: "/auth/google/callback/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "auth", path: "/auth/magic-generate/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "auth", path: "/auth/magic-sign-in/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "auth", path: "/auth/magic-sign-up/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "auth", path: "/auth/reset-password/{uidb64}/{token}/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "auth", path: "/auth/set-password/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "auth", path: "/auth/sign-in/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "auth", path: "/auth/sign-out/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "auth", path: "/auth/sign-up/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "auth", path: "/auth/spaces/email-check/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "auth", path: "/auth/spaces/forgot-password/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "auth", path: "/auth/spaces/gitea/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "auth", path: "/auth/spaces/gitea/callback/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "auth", path: "/auth/spaces/github/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "auth", path: "/auth/spaces/github/callback/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "auth", path: "/auth/spaces/gitlab/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "auth", path: "/auth/spaces/gitlab/callback/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "auth", path: "/auth/spaces/google/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "auth", path: "/auth/spaces/google/callback/",
        owned: &["GET"], proxied: &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "auth", path: "/auth/spaces/magic-generate/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "auth", path: "/auth/spaces/magic-sign-in/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "auth", path: "/auth/spaces/magic-sign-up/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "auth", path: "/auth/spaces/reset-password/{uidb64}/{token}/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "auth", path: "/auth/spaces/sign-in/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "auth", path: "/auth/spaces/sign-out/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "auth", path: "/auth/spaces/sign-up/",
        owned: &["POST"], proxied: &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
    RouteRow { group: "foundation", path: "/healthz",
        owned: &["GET", "HEAD"], proxied: &[] },
];

/// One task name the Rust worker owns. Covers every Open Dash task Django
/// defines (registered at worker boot or not); the Celery canvas builtins
/// and dead code are not Open Dash tasks and are excluded on both sides
/// (PIDASHCONV-1108).
pub struct TaskRow {
    pub name: &'static str,
}

/// The claimed worker registry, name-sorted.
pub const TASKS: &[TaskRow] = &[
    // Provenance: every Open Dash task name Django defines (worker-boot
    // registered or statically defined); the Celery canvas builtins and
    // dead code are excluded (PIDASHCONV-1108). Ownership mirrors
    // the worker builder's registrations, re-verified by
    // `mirror_registry_matches_tasks_table` on each `cargo test` run.
    TaskRow {
        name: "assistant.run_turn",
    },
    TaskRow {
        name: "assistant.sweep_stale_turns",
    },
    TaskRow {
        name: "managed_runner.expire_waiting_runs",
    },
    TaskRow {
        name: "open_dash.bgtasks.agent_ticker.fire_tick",
    },
    TaskRow {
        name: "open_dash.bgtasks.agent_ticker.scan_due_tickers",
    },
    TaskRow {
        name: "open_dash.bgtasks.analytic_plot_export.analytic_export_task",
    },
    TaskRow {
        name: "open_dash.bgtasks.cleanup_task.delete_api_logs",
    },
    TaskRow {
        name: "open_dash.bgtasks.cleanup_task.delete_email_notification_logs",
    },
    TaskRow {
        name: "open_dash.bgtasks.cleanup_task.delete_issue_description_versions",
    },
    TaskRow {
        name: "open_dash.bgtasks.cleanup_task.delete_page_versions",
    },
    TaskRow {
        name: "open_dash.bgtasks.cleanup_task.delete_webhook_logs",
    },
    TaskRow {
        name: "open_dash.bgtasks.copy_s3_object.copy_s3_objects_of_description_and_assets",
    },
    TaskRow {
        name: "open_dash.bgtasks.deletion_task.hard_delete",
    },
    TaskRow {
        name: "open_dash.bgtasks.deletion_task.soft_delete_related_objects",
    },
    TaskRow {
        name: "open_dash.bgtasks.dummy_data_task.create_dummy_data",
    },
    TaskRow {
        name: "open_dash.bgtasks.email_notification_task.send_email_notification",
    },
    TaskRow {
        name: "open_dash.bgtasks.email_notification_task.stack_email_notification",
    },
    TaskRow {
        name: "open_dash.bgtasks.event_tracking_task.track_event",
    },
    TaskRow {
        name: "open_dash.bgtasks.export_task.issue_export_task",
    },
    TaskRow {
        name: "open_dash.bgtasks.exporter_expired_task.delete_old_s3_link",
    },
    TaskRow {
        name: "open_dash.bgtasks.file_asset_task.delete_unuploaded_file_asset",
    },
    TaskRow {
        name: "open_dash.bgtasks.forgot_password_task.forgot_password",
    },
    TaskRow {
        name: "open_dash.bgtasks.git_sync_task.post_completion_comment",
    },
    TaskRow {
        name: "open_dash.bgtasks.git_sync_task.sync_all_bindings",
    },
    TaskRow {
        name: "open_dash.bgtasks.git_sync_task.sync_one_binding",
    },
    TaskRow {
        name: "open_dash.bgtasks.issue_activities_task.issue_activity",
    },
    TaskRow {
        name: "open_dash.bgtasks.issue_automation_task.archive_and_close_old_issues",
    },
    TaskRow {
        name: "open_dash.bgtasks.issue_description_version_sync.schedule_issue_description_version",
    },
    TaskRow {
        name: "open_dash.bgtasks.issue_description_version_sync.sync_issue_description_version",
    },
    TaskRow {
        name: "open_dash.bgtasks.issue_description_version_task.issue_description_version_task",
    },
    TaskRow {
        name: "open_dash.bgtasks.issue_version_sync.issue_task",
    },
    TaskRow {
        name: "open_dash.bgtasks.issue_version_sync.schedule_issue_version",
    },
    TaskRow {
        name: "open_dash.bgtasks.issue_version_sync.sync_issue_version",
    },
    TaskRow {
        name: "open_dash.bgtasks.logger_task.process_logs",
    },
    TaskRow {
        name: "open_dash.bgtasks.loop.fire_loop_target",
    },
    TaskRow {
        name: "open_dash.bgtasks.loop.scan_due_targets",
    },
    TaskRow {
        name: "open_dash.bgtasks.magic_link_code_task.magic_link",
    },
    TaskRow {
        name: "open_dash.bgtasks.notification_task.notifications",
    },
    TaskRow {
        name: "open_dash.bgtasks.page_transaction_task.page_transaction",
    },
    TaskRow {
        name: "open_dash.bgtasks.page_version_task.track_page_version",
    },
    TaskRow {
        name: "open_dash.bgtasks.project_add_user_email_task.project_add_user_email",
    },
    TaskRow {
        name: "open_dash.bgtasks.project_invitation_task.project_invitation",
    },
    TaskRow {
        name: "open_dash.bgtasks.recent_visited_task.recent_visited_task",
    },
    TaskRow {
        name: "open_dash.bgtasks.scheduler.fire_scheduler_binding",
    },
    TaskRow {
        name: "open_dash.bgtasks.scheduler.scan_due_bindings",
    },
    TaskRow {
        name: "open_dash.bgtasks.storage_metadata_task.get_asset_object_metadata",
    },
    TaskRow {
        name: "open_dash.bgtasks.user_activation_email_task.user_activation_email",
    },
    TaskRow {
        name: "open_dash.bgtasks.user_deactivation_email_task.user_deactivation_email",
    },
    TaskRow {
        name: "open_dash.bgtasks.user_email_update_task.send_email_update_confirmation",
    },
    TaskRow {
        name: "open_dash.bgtasks.user_email_update_task.send_email_update_magic_code",
    },
    TaskRow {
        name: "open_dash.bgtasks.webhook_task.model_activity",
    },
    TaskRow {
        name: "open_dash.bgtasks.webhook_task.send_webhook_deactivation_email",
    },
    TaskRow {
        name: "open_dash.bgtasks.webhook_task.webhook_activity",
    },
    TaskRow {
        name: "open_dash.bgtasks.webhook_task.webhook_send_task",
    },
    TaskRow {
        name: "open_dash.bgtasks.work_item_link_task.crawl_work_item_link_title",
    },
    TaskRow {
        name: "open_dash.bgtasks.workspace_invitation_task.workspace_invitation",
    },
    TaskRow {
        name: "open_dash.bgtasks.workspace_seed_task.workspace_seed",
    },
    TaskRow {
        name: "open_dash.license.bgtasks.tracer.instance_traces",
    },
    TaskRow {
        name: "runner.apply_agent_run_terminal_effects",
    },
    TaskRow {
        name: "runner.expire_stale_approvals",
    },
    TaskRow {
        name: "runner.fail_dedicated_runs",
    },
    TaskRow {
        name: "runner.fail_runs_on_offline_runners",
    },
    TaskRow {
        name: "runner.mark_offline_runners",
    },
    TaskRow {
        name: "runner.pause_engines_with_expired_credentials",
    },
    TaskRow {
        name: "runner.reconcile_agent_run_terminal_effects",
    },
    TaskRow {
        name: "runner.reconcile_stalled_runs",
    },
    TaskRow {
        name: "runner.reconcile_unsatisfiable_pins",
    },
    TaskRow {
        name: "runner.release_pins_on_offline_runners",
    },
    TaskRow {
        name: "runner.sweep_agent_chat_state",
    },
    TaskRow {
        name: "runner.sweep_chat_message_dedupe",
    },
    TaskRow {
        name: "runner.sweep_idle_sessions",
    },
    TaskRow {
        name: "runner.sweep_old_streams",
    },
    TaskRow {
        name: "runner.sweep_run_message_dedupe",
    },
    TaskRow {
        name: "runner.sweep_stale_runners",
    },
    TaskRow {
        name: "runner.sweep_stranded_dedicated_runs",
    },
];

/// The `routes --json` document.
pub fn routes_json() -> serde_json::Value {
    let mut groups = serde_json::Map::new();
    for (name, prefix) in GROUPS {
        let rows: Vec<serde_json::Value> = ROUTES
            .iter()
            .filter(|row| row.group == *name)
            .map(|row| {
                serde_json::json!({
                    "path": row.path,
                    "owned": row.owned,
                    "proxied": row.proxied,
                })
            })
            .collect();
        groups.insert(
            (*name).to_string(),
            serde_json::json!({"prefix": prefix, "routes": rows}),
        );
    }
    serde_json::json!({
        "meta": {
            "route_count": ROUTES.len(),
            "groups": GROUPS.len(),
        },
        "groups": groups,
    })
}

/// One-line human summary of the route inventory (bare `routes`).
pub fn routes_text() -> String {
    let mut out = format!("{} routes in {} groups\n", ROUTES.len(), GROUPS.len());
    for (name, prefix) in GROUPS {
        let count = ROUTES.iter().filter(|row| row.group == *name).count();
        out.push_str(&format!("{name} ({prefix}): {count}\n"));
    }
    out
}

/// Serialize one scheduler entry; crontab fields become match sets so
/// the checker compares semantics, not spellings (`*/1` vs `*`).
fn schedule_json(entry: &BeatEntry) -> serde_json::Value {
    let cadence = match &entry.cadence {
        Cadence::IntervalSecs(secs) => {
            serde_json::json!({"type": "interval_secs", "secs": secs})
        }
        Cadence::Crontab(cron) => {
            let field = |f: &pidash_jobs::schedule::CronField, min: u32, max: u32| {
                (min..=max).filter(|v| f.matches(*v)).collect::<Vec<_>>()
            };
            serde_json::json!({
                "type": "crontab",
                "minute": field(&cron.minute, 0, 59),
                "hour": field(&cron.hour, 0, 23),
                "day_of_month": field(&cron.day_of_month, 1, 31),
                "month_of_year": field(&cron.month_of_year, 1, 12),
                "day_of_week": field(&cron.day_of_week, 0, 6),
            })
        }
    };
    serde_json::json!({
        "name": entry.name,
        "task": entry.task,
        "cadence": cadence,
    })
}

/// The `jobs --json` document: the claimed registry plus the live
/// scheduler table (env overrides applied, values recorded).
pub fn jobs_json() -> serde_json::Value {
    let schedule = default_schedule();
    serde_json::json!({
        "meta": {
            "task_count": TASKS.len(),
            "rust_owned": TASKS.len(),
            "schedule_entries": schedule.len(),
        },
        "tasks": TASKS.iter().map(|row| serde_json::json!({
            "name": row.name,
            "owner": "rust",
        })).collect::<Vec<_>>(),
        "schedule": schedule.iter().map(schedule_json).collect::<Vec<_>>(),
    })
}

/// One-line human summary of the job inventory (bare `jobs`).
pub fn jobs_text() -> String {
    format!(
        "{} tasks ({} rust-owned), {} schedule entries\n",
        TASKS.len(),
        TASKS.len(),
        default_schedule().len(),
    )
}

/// Substitute every `{param}` / `{*param}` capture in `path` with `value`.
#[cfg(test)]
fn probe_path(path: &str, value: &str) -> String {
    let mut out = String::with_capacity(path.len());
    let mut rest = path;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        match rest[open..].find('}') {
            Some(end) => {
                out.push_str(value);
                rest = &rest[open + end + 1..];
            }
            None => {
                out.push_str(&rest[open..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

/// Probe values, one per Django converter family: `x` (slug/str/path),
/// `1` (int), a lowercase UUID (uuid). Handlers proxy shapes Django's
/// converters would reject, so ownership needs a valid-shape probe.
#[cfg(test)]
const PROBE_VALUES: &[&str] = &["x", "1", "8dbd5acc-b3ce-4259-91b2-570768a0b918"];

/// Marker status the stub upstream answers with: proxied requests come
/// back 599, owned handlers never do. Status-only probing stays exact
/// (no body sniffing, so HEAD and streams are safe).
#[cfg(test)]
const PROXY_MARKER: u16 = 599;

/// The pin-test app: every flag on (Rust serves all it owns), a stub
/// upstream answering [`PROXY_MARKER`] (proxied requests are exactly
/// the 599s), no pools (DB-backed handlers answer 500, never 599).
#[cfg(test)]
async fn pin_app() -> axum::Router {
    let stub = axum::Router::new().fallback(|| async {
        (
            axum::http::StatusCode::from_u16(PROXY_MARKER).expect("marker status"),
            "parity-stub",
        )
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("stub bind");
    let addr = listener.local_addr().expect("stub addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, stub.into_make_service())
            .with_graceful_shutdown(std::future::pending::<()>())
            .await;
    });
    let mut flags = EdgeFlags::all_off();
    for prefix in Prefix::ALL {
        flags.set(prefix, true);
    }
    let edge = EdgeHandle::new(format!("http://{addr}"), flags).expect("test edge");
    build_router_with_overlay(AppState::with_edge("parity-test", edge), Overlay::new())
}

/// Probe one method+path; `Ok(status)` or `Err` on the hang guard.
#[cfg(test)]
async fn probe_status(
    app: &axum::Router,
    method: &str,
    path: &str,
) -> Result<axum::http::StatusCode, tokio::time::error::Elapsed> {
    use tower::ServiceExt;
    let request = axum::http::Request::builder()
        .method(method)
        .uri(path)
        .body(axum::body::Body::empty())
        .expect("probe request");
    let fut = app.clone().oneshot(request);
    let response = tokio::time::timeout(std::time::Duration::from_secs(5), fut)
        .await?
        .expect("router error is infallible");
    Ok(response.status())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Assistant-model seam double for registration-only tests: the
    /// trait defaults with a canned title (no test here drives
    /// dispatch).
    #[derive(Debug)]
    struct DefaultSeam;

    impl pidash_services::extensions::AssistantModelSeam for DefaultSeam {
        fn generate_title(
            &self,
            request: pidash_services::extensions::TitleRequest,
        ) -> pidash_services::extensions::SeamFuture<
            '_,
            Result<String, pidash_services::extensions::TitleError>,
        > {
            let _ = request;
            Box::pin(async move { Ok("canned".to_owned()) })
        }

        fn editor_task(
            &self,
            request: pidash_services::extensions::EditorTaskRequest,
        ) -> pidash_services::extensions::SeamFuture<
            '_,
            Result<String, pidash_services::extensions::EditorTaskError>,
        > {
            let _ = request;
            Box::pin(async move { Ok("canned task".to_owned()) })
        }
    }

    /// Structural sanity: sorted, unique, well-formed rows over known
    /// groups and tracked methods, owned/proxied disjoint.
    #[test]
    fn inventory_rows_are_well_formed() {
        let groups: Vec<&str> = GROUPS.iter().map(|(name, _)| *name).collect();
        let mut seen = std::collections::HashSet::new();
        let mut last_key = (0usize, String::new());
        let mut first = true;
        for row in ROUTES {
            assert!(
                groups.contains(&row.group),
                "{}: unknown group {}",
                row.path,
                row.group
            );
            assert!(row.path.starts_with('/'), "path must be absolute");
            assert!(
                seen.insert((row.group, row.path)),
                "duplicate row {} {}",
                row.group,
                row.path
            );
            let group_index = groups
                .iter()
                .position(|name| *name == row.group)
                .expect("group");
            let key = (group_index, row.path.to_string());
            assert!(
                first || key >= last_key,
                "rows must be grouped and path-sorted ({} {} after {})",
                row.group,
                row.path,
                last_key.1,
            );
            first = false;
            last_key = key;
            for method in row.owned.iter().chain(row.proxied.iter()) {
                assert!(
                    TRACKED_METHODS.contains(method),
                    "{}: untracked method {method}",
                    row.path
                );
            }
            for method in row.owned {
                assert!(
                    !row.proxied.contains(method),
                    "{}: {method} both owned and proxied",
                    row.path
                );
            }
            assert!(
                probe_path(row.path, "x").find('{').is_none(),
                "{}: unclosed capture",
                row.path
            );
        }
        let mut task_seen = std::collections::HashSet::new();
        let mut last_task = "";
        for row in TASKS {
            assert!(task_seen.insert(row.name), "duplicate task {}", row.name);
            assert!(
                row.name >= last_task,
                "tasks must be name-sorted ({} after {last_task})",
                row.name
            );
            last_task = row.name;
        }
    }

    /// The fallback premise: an unregistered path proxies (the stub
    /// marker here).
    #[tokio::test]
    async fn unregistered_paths_proxy() {
        let app = pin_app().await;
        for path in ["/parity-no-such-path/", "/api/parity-no-such-path/"] {
            let status = probe_status(&app, "GET", path)
                .await
                .expect("probe must not hang");
            assert_eq!(status.as_u16(), PROXY_MARKER, "{path}");
        }
    }

    /// Re-probe a 405 for its router fingerprint: axum's 405 carries an
    /// Allow header and an empty body; a handler-made 405 differs and
    /// must be listed as owned (reviewed), never silently unlisted.
    async fn probe_405_details(app: &axum::Router, method: &str, path: &str) -> (bool, usize) {
        use tower::ServiceExt;
        let request = axum::http::Request::builder()
            .method(method)
            .uri(path)
            .body(axum::body::Body::empty())
            .expect("probe request");
        let fut = app.clone().oneshot(request);
        let Ok(Ok(response)) = tokio::time::timeout(std::time::Duration::from_secs(5), fut).await
        else {
            return (false, usize::MAX);
        };
        let allow = response.headers().contains_key(axum::http::header::ALLOW);
        let len = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .map(|body| body.len())
            .unwrap_or(usize::MAX);
        (allow, len)
    }

    /// The worker registry, rebuilt exactly like the worker builder (mirror it
    /// on any registration change): `PgPool` groups register for real
    /// over a lazy pool (no I/O); `Pools` groups register stubs over
    /// the same name constants the real register fns consume (`Pools`
    /// cannot be built without a database). The table's rust set must
    /// equal the const union, and the registry must own exactly the
    /// table's rust names. Residual: a registration outside these
    /// consts is invisible here (`Registry` has no iterator) — review
    /// catches it, and the parity diff flags the behavior change.
    #[tokio::test]
    async fn mirror_registry_matches_tasks_table() {
        use pidash_jobs::tasks_cleanup;
        use pidash_jobs::worker::{Handler, Registry, Verdict};

        let pool =
            sqlx::PgPool::connect_lazy("postgres://localhost:1/unused").expect("lazy pool builds");
        let mut registry = Registry::new();
        let stub = || {
            let handler: Handler = std::sync::Arc::new(|_| Box::pin(async { Ok(Verdict::Ack) }));
            handler
        };
        // Stub-backed: the exact names the `Pools`-taking registers own
        // (same precedent as `worker_registry_owns_all_d09_local_tasks`).
        for spec in tasks_cleanup::cleanup::TASKS {
            registry.register(spec.task, stub());
        }
        for name in [
            tasks_cleanup::SOFT_DELETE_TASK,
            tasks_cleanup::HARD_DELETE_TASK,
        ] {
            registry.register(name, stub());
        }
        registry.register(pidash_jobs::tasks_webhooks::PROCESS_LOGS_TASK, stub());
        // `register_sink_tasks`, `register_visit_page_handlers` and
        // `register_link_crawl_handler` take `Pools` too (PIDASHCONV-1107):
        // stubs over the same name consts the real calls register.
        registry.register(pidash_jobs::tasks_webhooks::TRACK_EVENT_TASK, stub());
        registry.register(
            pidash_jobs::tasks_webhooks::RECENT_VISITED_TASK_NAME,
            stub(),
        );
        registry.register(
            pidash_jobs::tasks_webhooks::PAGE_TRANSACTION_TASK_NAME,
            stub(),
        );
        for name in pidash_jobs::tasks_webhooks::link_crawl::TASK_NAMES {
            registry.register(name, stub());
        }
        registry.register(pidash_jobs::tasks_webhooks::ARCHIVE_AND_CLOSE_TASK, stub());
        // `register_activity_task` takes `Pools` too (PIDASHCONV-836): a
        // stub over the same name const the real call registers.
        registry.register(pidash_jobs::tasks_webhooks::ISSUE_ACTIVITY_TASK, stub());
        // The webhook send + fan-out registers take `Pools` as well
        // (PIDASHCONV-1105): stubs over the same name consts.
        registry.register(
            pidash_jobs::tasks_webhooks::webhook_send::WEBHOOK_SEND_TASK_NAME,
            stub(),
        );
        registry.register(
            pidash_jobs::tasks_webhooks::webhook_send::DEACTIVATION_EMAIL_TASK_NAME,
            stub(),
        );
        registry.register(
            pidash_jobs::tasks_webhooks::webhook_fanout::WEBHOOK_ACTIVITY_TASK_NAME,
            stub(),
        );
        registry.register(
            pidash_jobs::tasks_webhooks::webhook_fanout::MODEL_ACTIVITY_TASK_NAME,
            stub(),
        );
        // Real registrations (the same calls the worker builder makes).
        tasks_cleanup::register_versions(&mut registry, pool.clone());
        tasks_cleanup::assets::register_assets(
            &mut registry,
            pool.clone(),
            std::sync::Arc::new(tasks_cleanup::assets::LiveS3ObjectStore::from_settings(
                &pidash_db::config::Settings::test_defaults(),
            )),
            std::sync::Arc::new(tasks_cleanup::assets::NoopLiveConvert),
        );
        let seed_settings = pidash_db::config::Settings::test_defaults();
        tasks_cleanup::register_workspace_seed(
            &mut registry,
            pool.clone(),
            Some(std::env::temp_dir()),
            seed_settings.pidash_agent.clone(),
            std::sync::Arc::new(DefaultSeam),
        );
        tasks_cleanup::dummy_data::register(&mut registry, pool.clone());
        // The same call the worker builder makes (PIDASHCONV-858): construction
        // does no I/O (lazy client, resolved settings), so the lazy
        // pool suffices and no S3 endpoint is needed here.
        tasks_cleanup::register_expiry(
            &mut registry,
            pool.clone(),
            std::sync::Arc::new(tasks_cleanup::expiry::LiveS3Deleter::from_settings(
                &pidash_db::config::Settings::test_defaults(),
            )),
        );
        pidash_jobs::integrations::git_sync::register_git_sync_tasks(
            &mut registry,
            pool.clone(),
            pidash_jobs::integrations::git_sync::LiveProviders::from_env(),
            None,
        );
        pidash_jobs::license::tasks::register(&mut registry, pool.clone());
        pidash_jobs::assistant::register_sweep_handler(
            &mut registry,
            pool.clone(),
            None,
            // The same configured limit the worker builder passes (test defaults:
            // 330, like Django's unset default).
            pidash_db::config::Settings::test_defaults()
                .assistant
                .turn_hard_limit,
        );
        pidash_jobs::loop_scan::register_scanner(&mut registry, pool.clone());
        pidash_jobs::loop_fire::register_fire(&mut registry, pool.clone());
        pidash_jobs::tasks_ticker::scan::register_scanners(&mut registry, pool.clone());
        // Real registrations (the same calls the worker builder makes): the
        // live tick seam over test-default settings, and the live
        // scheduler dispatch. Construction does no I/O, so the lazy
        // pool suffices.
        let dispatch_settings = pidash_db::config::Settings::test_defaults();
        // The same CE assistant seam the worker builder installs (PIDASHCONV-1054).
        let dispatch_assistant_seam =
            std::sync::Arc::new(pidash_api::assistant::model_seam::CeAssistantSeam::new(
                std::sync::Arc::new(dispatch_settings.clone()),
            ));
        pidash_jobs::tasks_ticker::fire_tick::register_fire_tick(
            &mut registry,
            pool.clone(),
            std::sync::Arc::new(pidash_jobs::orchestration::LiveFireTickSeam::new(
                pool.clone(),
                dispatch_settings.pidash_agent.clone(),
                None,
                dispatch_settings.runner.clone(),
                dispatch_assistant_seam.clone(),
            )),
        );
        pidash_jobs::tasks_ticker::fire_binding::register_fire_binding(
            &mut registry,
            pool.clone(),
            pidash_jobs::orchestration::live_scheduler_dispatch(
                pool.clone(),
                dispatch_settings.pidash_agent,
                None,
                dispatch_settings.runner.clone(),
                dispatch_assistant_seam,
            ),
        );
        pidash_jobs::tasks_mail::register_notifications_task(&mut registry, pool.clone());
        // D-07 membership mail (PIDASHCONV-1104): the same calls
        // `the worker builder makes — the T6 four plus project_invitation.
        pidash_jobs::tasks_mail::register_membership_mail_tasks(&mut registry, pool.clone());
        pidash_jobs::tasks_mail::register_project_invitation_task(&mut registry, pool.clone());
        // The same call the worker builder makes (PIDASHCONV-1103): pool-only
        // handlers over the lazy pool, no I/O.
        pidash_jobs::tasks_mail::register_auth_mail_tasks(&mut registry, pool.clone());
        // Runner tasks (PIDASHCONV-859): the real worker-builder calls —
        // the providers construct with no I/O (lazy pool, no Redis
        // client, test-default settings).
        let runner_settings = pidash_db::config::Settings::test_defaults();
        let runner_seams = std::sync::Arc::new(crate::runner_seams::RunnerSeams::new(
            pool.clone(),
            None,
            &runner_settings,
            std::sync::Arc::new(pidash_api::assistant::model_seam::CeAssistantSeam::new(
                std::sync::Arc::new(runner_settings.clone()),
            )),
        ));
        pidash_jobs::runner_runs::register_runner_runs_tasks(
            &mut registry,
            pool.clone(),
            runner_seams.clone(),
        );
        pidash_jobs::runner_runs::register_sweeps_runs_tasks(
            &mut registry,
            pool.clone(),
            runner_seams.clone(),
            runner_seams.clone(),
        );
        pidash_jobs::runner_runs::register_offline_recovery_tasks(
            &mut registry,
            pool.clone(),
            runner_seams.clone(),
        );
        pidash_jobs::runner_runs::register_unsatisfiable_pins_tasks(
            &mut registry,
            pool.clone(),
            runner_seams,
        );
        pidash_jobs::runner_runs::register_pidash_agent_pause_tasks(&mut registry, pool.clone());
        // Managed wait expiry (P3 step A): the only execute-plane
        // handler that survives; same call the worker builder makes —
        // real register over the lazy pool, no forward override
        // (handlers never run here).
        let execute_settings =
            pidash_db::config::Settings::from_env().expect("settings parse in test env");
        pidash_jobs::runner_runs::waiting_expiry::register_waiting_expiry_tasks(
            &mut registry,
            pool.clone(),
            execute_settings.pidash_agent.clone(),
            std::sync::Arc::new(
                pidash_jobs::runner_runs::waiting_expiry::LiveExecuteSeams::new(pool.clone()),
            ),
        );
        // The same call the worker builder makes (PIDASHCONV-865): every seam
        // constructor is lazy (no I/O), so the mirror builds them over
        // the lazy pool and a never-dialed Redis URL.
        pidash_jobs::tasks_mail::register_email_notification_tasks(
            &mut registry,
            pidash_jobs::tasks_mail::email_notification::stack_handler(
                std::sync::Arc::new(
                    pidash_jobs::tasks_mail::email_notification::SqlStackStore::new(pool.clone()),
                ),
                std::sync::Arc::new(pidash_jobs::tasks_mail::live::QueueStackOutbox::new(
                    pool.clone(),
                )),
            ),
            pidash_jobs::tasks_mail::email_notification::send_handler(
                std::sync::Arc::new(
                    pidash_jobs::tasks_mail::live::LiveRedisMail::from_url("redis://localhost:1/")
                        .expect("redis url parses"),
                ),
                std::sync::Arc::new(pidash_jobs::tasks_mail::live::SqlMailDb::new(pool.clone())),
                std::sync::Arc::new(
                    pidash_jobs::tasks_mail::live::IssueUpdatesRenderer::new()
                        .expect("renderer builds"),
                ),
                std::sync::Arc::new(pidash_jobs::tasks_mail::live::SmtpMailer::new()),
            ),
        );
        // Export tasks (PIDASHCONV-1106): the same calls the worker builder makes
        // (pool-only handlers, no I/O at registration).
        pidash_jobs::tasks_export::register_issue_export_task(&mut registry, pool.clone());
        pidash_jobs::tasks_export::register_analytic_task(&mut registry, pool.clone());
        // Assistant turn (PIDASHCONV-863): the same call the worker builder makes
        // (live seam over the lazy pool, no Redis client, test-default
        // settings; construction does no I/O).
        pidash_jobs::assistant::register_turn_handler(
            &mut registry,
            pool.clone(),
            std::sync::Arc::new(
                pidash_api::turn::live::LiveTurnSeam::new(
                    pool.clone(),
                    std::sync::Arc::new(execute_settings.clone()),
                    None,
                )
                .expect("live turn seam builds"),
            ),
            // The same configured soft limit the worker builder passes (test env:
            // 300, like Django's unset default).
            execute_settings.assistant.turn_soft_limit,
        );

        // The const union, independent of the table.
        let mut expected_rust = std::collections::BTreeSet::new();
        expected_rust.extend(tasks_cleanup::cleanup::TASKS.iter().map(|spec| spec.task));
        expected_rust.extend(tasks_cleanup::versions::ALL_VERSION_TASKS);
        expected_rust.extend([
            tasks_cleanup::assets::TASK_DELETE_UNUPLOADED,
            tasks_cleanup::assets::TASK_GET_METADATA,
            tasks_cleanup::assets::TASK_COPY_S3_OBJECTS,
            tasks_cleanup::SOFT_DELETE_TASK,
            tasks_cleanup::HARD_DELETE_TASK,
            tasks_cleanup::WORKSPACE_SEED_TASK_NAME,
            tasks_cleanup::dummy_data::TASK_NAME,
            tasks_cleanup::TASK_DELETE_OLD_S3_LINK,
            pidash_jobs::tasks_webhooks::PROCESS_LOGS_TASK,
            pidash_jobs::tasks_webhooks::TRACK_EVENT_TASK,
            pidash_jobs::tasks_webhooks::RECENT_VISITED_TASK_NAME,
            pidash_jobs::tasks_webhooks::PAGE_TRANSACTION_TASK_NAME,
            pidash_jobs::tasks_webhooks::ISSUE_ACTIVITY_TASK,
            pidash_jobs::tasks_webhooks::webhook_send::WEBHOOK_SEND_TASK_NAME,
            pidash_jobs::tasks_webhooks::webhook_send::DEACTIVATION_EMAIL_TASK_NAME,
            pidash_jobs::tasks_webhooks::webhook_fanout::WEBHOOK_ACTIVITY_TASK_NAME,
            pidash_jobs::tasks_webhooks::webhook_fanout::MODEL_ACTIVITY_TASK_NAME,
        ]);
        expected_rust.extend(pidash_jobs::tasks_webhooks::link_crawl::TASK_NAMES);
        expected_rust.extend(pidash_jobs::integrations::git_sync::TASK_NAMES);
        expected_rust.insert(pidash_jobs::license::tasks::TASK_NAME);
        expected_rust.extend(pidash_jobs::assistant::TASK_NAMES);
        expected_rust.extend(pidash_jobs::loop_scan::TASK_NAMES);
        expected_rust.insert(pidash_jobs::tasks_webhooks::ARCHIVE_AND_CLOSE_TASK);
        expected_rust.extend([
            pidash_jobs::tasks_ticker::scan::SCAN_DUE_TICKERS_TASK,
            pidash_jobs::tasks_ticker::scan::SCAN_DUE_BINDINGS_TASK,
            pidash_jobs::tasks_ticker::scan::FIRE_TICK_TASK,
            pidash_jobs::tasks_ticker::scan::FIRE_SCHEDULER_BINDING_TASK,
            pidash_jobs::runner_runs::waiting_expiry::EXPIRE_WAITING_RUNS_TASK,
        ]);
        expected_rust.insert(pidash_jobs::tasks_mail::NOTIFICATIONS_TASK);
        expected_rust.extend(pidash_jobs::runner_runs::TASK_NAMES);
        expected_rust.insert(pidash_jobs::tasks_mail::SEND_EMAIL_NOTIFICATION_TASK);
        expected_rust.insert(pidash_jobs::tasks_mail::STACK_EMAIL_NOTIFICATION_TASK);
        // D-07 membership mail (PIDASHCONV-1104): the T6 four plus the
        // project invitation task.
        expected_rust.extend(pidash_jobs::tasks_mail::membership_mail::MEMBERSHIP_MAIL_TASKS);
        expected_rust.insert(pidash_jobs::tasks_mail::membership_mail::PROJECT_INVITATION_TASK);
        // Auth mail (PIDASHCONV-1103): the T5 four.
        expected_rust.extend(pidash_jobs::tasks_mail::AUTH_MAIL_TASKS);
        expected_rust.extend([
            pidash_jobs::tasks_export::ISSUE_EXPORT_TASK,
            pidash_jobs::tasks_export::ANALYTIC_EXPORT_TASK,
        ]);
        // Count pins: a const that grows must update the table too.
        assert_eq!(
            tasks_cleanup::cleanup::TASKS.len(),
            5,
            "cleanup group drifted"
        );
        assert_eq!(
            tasks_cleanup::versions::ALL_VERSION_TASKS.len(),
            7,
            "versions group drifted"
        );
        assert_eq!(
            pidash_jobs::integrations::git_sync::TASK_NAMES.len(),
            3,
            "git_sync group drifted"
        );
        assert_eq!(
            pidash_jobs::loop_scan::TASK_NAMES.len(),
            2,
            "loop_scan group drifted"
        );
        assert_eq!(
            pidash_jobs::runner_runs::TASK_NAMES.len(),
            17,
            "runner_runs group drifted"
        );
        assert_eq!(
            pidash_jobs::tasks_mail::membership_mail::MEMBERSHIP_MAIL_TASKS.len(),
            4,
            "membership group drifted"
        );
        assert_eq!(
            pidash_jobs::tasks_mail::AUTH_MAIL_TASKS.len(),
            4,
            "auth mail group drifted"
        );
        // 81 -> 78 with the retired execute plane (f77224102), then -> 75
        // with the three github_sync_task names (#3041).
        assert_eq!(expected_rust.len(), 75, "worker-owned count drifted");

        let table_rust: std::collections::BTreeSet<&str> =
            TASKS.iter().map(|row| row.name).collect();
        assert_eq!(table_rust, expected_rust, "table rust set != const union");

        for row in TASKS {
            assert!(
                registry.owns(row.name),
                "registry ownership of {}",
                row.name
            );
        }
        // Deliberately unregistered: restore (BUG-DEL-2) is not a Django
        // task at all, so it is not in the table either.
        assert!(!registry.owns(tasks_cleanup::RESTORE_TASK_NAME));
        assert_github_sync_task_retired(&table_rust, |name| registry.owns(name));
    }

    /// The legacy `github_sync_task` module Rust retired in PDASHOSS01-358
    /// (#3041). Django still defines and enqueues these tasks
    /// (`bgtasks/github_sync_task.py`, `github_signals.py`) until
    /// PDASHOSS01-359, so a parity port could plausibly bring one back.
    /// `git_sync_task.*` replaces them.
    const RETIRED_GITHUB_SYNC_PREFIX: &str = "open_dash.bgtasks.github_sync_task.";
    const RETIRED_GITHUB_SYNC_TASKS: [&str; 3] = [
        "open_dash.bgtasks.github_sync_task.post_completion_comment",
        "open_dash.bgtasks.github_sync_task.sync_all_repos",
        "open_dash.bgtasks.github_sync_task.sync_one_repo",
    ];

    /// No table row may sit in the retired module (by prefix, so a renamed
    /// or new task there is caught too), and the registry may not own a
    /// retired name. The registry has no iterator, so it is checked by
    /// exact name only.
    fn assert_github_sync_task_retired(
        table_rust: &std::collections::BTreeSet<&str>,
        registry_owns: impl Fn(&str) -> bool,
    ) {
        let leaked: Vec<&str> = table_rust
            .iter()
            .copied()
            .filter(|name| name.starts_with(RETIRED_GITHUB_SYNC_PREFIX))
            .collect();
        assert!(
            leaked.is_empty(),
            "table lists retired github_sync_task names: {leaked:?}"
        );
        for retired in RETIRED_GITHUB_SYNC_TASKS {
            assert!(!registry_owns(retired), "registry still owns {retired}");
        }
    }

    /// The retired-name guard rejects any name in the retired module, not
    /// only the three that existed (the inline loop it replaced missed a
    /// renamed task), and still rejects a registry that owns one.
    #[test]
    #[should_panic(expected = "table lists retired github_sync_task names")]
    fn retired_github_sync_guard_rejects_any_table_name_in_the_module() {
        let mut table: std::collections::BTreeSet<&str> =
            TASKS.iter().map(|row| row.name).collect();
        table.insert("open_dash.bgtasks.github_sync_task.sync_one_repo_v2");
        assert_github_sync_task_retired(&table, |_| false);
    }

    #[test]
    #[should_panic(expected = "registry still owns")]
    fn retired_github_sync_guard_rejects_a_registry_owner() {
        let table: std::collections::BTreeSet<&str> = TASKS.iter().map(|row| row.name).collect();
        assert_github_sync_task_retired(&table, |name| {
            name == "open_dash.bgtasks.github_sync_task.sync_all_repos"
        });
    }

    /// Main's table passes the guard (git_sync_task.* is a different module).
    #[test]
    fn retired_github_sync_guard_accepts_the_current_table() {
        let table: std::collections::BTreeSet<&str> = TASKS.iter().map(|row| row.name).collect();
        assert!(table.contains("open_dash.bgtasks.git_sync_task.sync_one_binding"));
        assert_github_sync_task_retired(&table, |_| false);
    }

    /// The schedule serializer: spot-check set shapes (full content is
    /// diffed against Django by the parity checker).
    #[test]
    fn schedule_sets_serialize() {
        let doc = jobs_json();
        let schedule = doc
            .get("schedule")
            .and_then(|v| v.as_array())
            .expect("schedule");
        assert_eq!(schedule.len(), 30);
        let find = |name: &str| {
            schedule
                .iter()
                .find(|entry| entry.get("name").and_then(|v| v.as_str()) == Some(name))
                .unwrap_or_else(|| panic!("{name}"))
        };
        let every_minute = find("scan-due-agent-tickers");
        assert_eq!(
            every_minute.get("task").and_then(|v| v.as_str()).unwrap(),
            "open_dash.bgtasks.agent_ticker.scan_due_tickers"
        );
        let cadence = every_minute.get("cadence").unwrap();
        assert_eq!(
            cadence.get("type").and_then(|v| v.as_str()).unwrap(),
            "crontab"
        );
        assert_eq!(
            cadence
                .get("minute")
                .and_then(|v| v.as_array())
                .unwrap()
                .len(),
            60
        );
        let daily = find("check-every-day-to-delete-hard-delete");
        let cadence = daily.get("cadence").unwrap();
        assert_eq!(
            cadence.get("minute").and_then(|v| v.as_array()).unwrap(),
            &vec![serde_json::Value::from(0)]
        );
        assert_eq!(
            cadence.get("hour").and_then(|v| v.as_array()).unwrap(),
            &vec![serde_json::Value::from(0)]
        );
        let interval = find("runner-reconcile-stalled-runs");
        let cadence = interval.get("cadence").unwrap();
        assert_eq!(
            cadence.get("type").and_then(|v| v.as_str()).unwrap(),
            "interval_secs"
        );
        assert_eq!(cadence.get("secs").and_then(|v| v.as_u64()).unwrap(), 30);
    }

    /// Every inventory row, re-probed against the real router: owned
    /// methods serve (any non-marker status — handlers answer 2xx/3xx/
    /// 4xx/5xx from here), proxied methods return the stub marker, and
    /// unlisted methods 405 from the router (Allow header, empty body).
    /// Parameters probe once per converter family (`x`, `1`, UUID):
    /// handlers proxy shapes Django's converters would reject, so one
    /// serving substitution proves ownership. Failures aggregate: one
    /// run shows every drifted row.
    #[tokio::test]
    async fn pin_routes_match_router() {
        let app = pin_app().await;
        let mut failures = Vec::new();
        for row in ROUTES {
            for method in TRACKED_METHODS {
                let owned = row.owned.contains(method);
                let proxied = row.proxied.contains(method);
                // Owned is existential: handlers proxy shapes Django's
                // converters would reject, so one serving substitution
                // proves ownership (a hang also proves a handler ran).
                let mut owned_all_marker = owned;
                for value in PROBE_VALUES {
                    let path = probe_path(row.path, value);
                    let status = match probe_status(&app, method, &path).await {
                        Ok(status) => status,
                        Err(_) if owned => {
                            eprintln!("note: {method} {path} hung (owned)");
                            owned_all_marker = false;
                            continue;
                        }
                        Err(_) => {
                            failures.push(format!(
                                "{method} {} [{}]: hung (expected {})",
                                row.path,
                                value,
                                if proxied { "proxied" } else { "router 405" },
                            ));
                            continue;
                        }
                    };
                    let code = status.as_u16();
                    if owned {
                        if code != PROXY_MARKER {
                            owned_all_marker = false;
                        }
                    } else if proxied {
                        if code != PROXY_MARKER {
                            failures.push(format!(
                                "{method} {} [{value}]: status {code}, table says proxied",
                                row.path
                            ));
                        }
                    } else if code != 405 {
                        failures.push(format!(
                            "{method} {} [{value}]: status {code}, table lists neither (expected router 405)",
                            row.path
                        ));
                    } else {
                        let (allow, len) = probe_405_details(&app, method, &path).await;
                        if !allow || len != 0 {
                            failures.push(format!(
                                "{method} {} [{value}]: 405 is handler-made (allow={allow} len={len}), list it as owned",
                                row.path
                            ));
                        }
                    }
                }
                if owned && owned_all_marker {
                    failures.push(format!(
                        "{method} {}: proxied every substitution, table says owned",
                        row.path
                    ));
                }
            }
        }
        assert!(
            failures.is_empty(),
            "{} drifted probes:\n{}",
            failures.len(),
            failures.join("\n")
        );
    }
}
