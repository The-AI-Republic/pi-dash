#![forbid(unsafe_code)]

//! The one public surface the cloud overlay may depend on.
//!
//! `pidash-sdk` contains no logic, only `pub use` re-exports grouped into
//! coarse modules. The overlay (`private-pi-dash/rust-cloud`) depends on
//! this crate; every other OSS path is internal and may change without
//! notice (see "Overlay surface" in `rust-api/README.md`).
//!
//! Seeded by OVL-02 (PIDASHCONV-1540) with every OSS path the overlay
//! imports at private `main` `68a7486` (scan of `use pidash_*` and
//! `pidash_*::` over `rust-cloud/**/*.rs`; brace groups expanded, qualified
//! method calls and enum variants folded to their parent item, brace-prefix
//! module hits excluded). OVL-03 (PIDASHCONV-1541)..OVL-07 (PIDASHCONV-1545)
//! add their new public items here as they land.
//!
//! Adding an export: add the `pub use` line below, the matching
//! `module::Name` entry in `tests/surface.rs`, and the
//! `opendash_sdk::module::Name` line (sorted) in `SURFACE.txt`. The surface
//! test fails when the three drift apart; removing or renaming an export
//! therefore shows up as a reviewed diff, never as a surprise overlay
//! breakage.

/// Serve/worker composition: router builders, the overlay hook, the edge
/// handle, the middleware stack with the session store, and worker
/// registration. OVL-03 (PIDASHCONV-1541) added
/// `ServeBuilder`/`WorkerBuilder` (`ServeParts`/`BuiltWorker`) here;
/// OVL-04 (PIDASHCONV-1542)..OVL-07 (PIDASHCONV-1545) extend it.
pub mod startup {
    pub use opendash_api::build_router_with_overlay;
    pub use opendash_api::edge::owned; // canonical cutover router (PIDASHCONV-1593).
    pub use opendash_api::edge::proxy;
    pub use opendash_api::edge::EdgeHandle; // also imported by the overlay as `opendash_api::EdgeHandle`.
    pub use opendash_api::stack;
    pub use opendash_api::startup::{BuiltWorker, ServeBuilder, ServeParts, WorkerBuilder};
    pub use opendash_api::CorsConfig;
    pub use opendash_api::EdgeFlags;
    pub use opendash_api::LoggingConfig;
    pub use opendash_api::Overlay;
    pub use opendash_api::PgSessionStore;
    pub use opendash_api::QueueSink;
    pub use opendash_api::SecurityConfig;
    pub use opendash_api::SessionConfig;
}

/// Shared state and seam traits: `AppState`, the desktop request gate,
/// and the services extension seams the overlay implements.
pub mod state {
    pub use opendash_api::desktop_gate::header_value;
    pub use opendash_api::desktop_gate::OpenDashAgentDesktopCredential;
    pub use opendash_api::desktop_gate::OpenDashAgentDesktopRequestGate;
    pub use opendash_api::state::AppState; // also imported by the overlay as `opendash_api::AppState`.
    pub use opendash_services::extensions::AssistantModelSeam;
    pub use opendash_services::extensions::CredentialError;
    pub use opendash_services::extensions::CredentialUnavailable;
    pub use opendash_services::extensions::OpenDashAgentProfile;
    pub use opendash_services::extensions::SeamFuture;
    pub use opendash_services::extensions::TitleError;
    pub use opendash_services::extensions::TitleRequest;
}

/// ORM write services (`opendash_services::domain`): the write context
/// plus the assistant/identity/projects/tokens/workspaces writers the
/// overlay calls. Populated by PIDASHCONV-1663 (OVL-13 needs); ORM-02
/// (PIDASHCONV-1520) landed without populating it.
pub mod domain {
    pub use opendash_services::domain::assistant::delete_llm_config;
    pub use opendash_services::domain::assistant::insert_llm_config;
    pub use opendash_services::domain::assistant::save_llm_config_full;
    pub use opendash_services::domain::assistant::stamp_llm_config_verified;
    pub use opendash_services::domain::assistant::LlmConfigFullSave;
    pub use opendash_services::domain::assistant::LlmConfigInsert;
    // Desktop session handoff (desktop_unified_signin §5): the overlay's
    // cloud redeem (desktop JWT pair) calls the same domain checks.
    pub use opendash_services::domain::desktop_handoff::challenge_for_verifier;
    pub use opendash_services::domain::desktop_handoff::issue_handoff;
    pub use opendash_services::domain::desktop_handoff::redeem_handoff;
    pub use opendash_services::domain::desktop_handoff::HandoffDbError;
    pub use opendash_services::domain::desktop_handoff::HandoffError;
    pub use opendash_services::domain::desktop_handoff::IssuedHandoff;
    pub use opendash_services::domain::desktop_handoff::RedeemedHandoff;
    pub use opendash_services::domain::desktop_handoff::HANDOFF_DISABLED;
    pub use opendash_services::domain::desktop_handoff::HANDOFF_TTL_SECS;
    pub use opendash_services::domain::identity::account::create_account;
    pub use opendash_services::domain::identity::account::update_account_metadata;
    pub use opendash_services::domain::identity::account::update_account_rotated_tokens;
    pub use opendash_services::domain::identity::account::update_account_upsert;
    pub use opendash_services::domain::identity::account::AccountUpsert;
    pub use opendash_services::domain::identity::account::NewAccount;
    pub use opendash_services::domain::identity::account::TokenFields;
    pub use opendash_services::domain::identity::get_or_create_profile;
    pub use opendash_services::domain::identity::insert_default_profile;
    pub use opendash_services::domain::identity::insert_provisioned_user;
    pub use opendash_services::domain::identity::insert_user_notification_preference;
    pub use opendash_services::domain::identity::make_unusable_password;
    pub use opendash_services::domain::identity::set_profile_last_workspace;
    pub use opendash_services::domain::identity::update_user_fields;
    pub use opendash_services::domain::identity::update_user_last_login_time;
    pub use opendash_services::domain::identity::update_user_relogin;
    pub use opendash_services::domain::identity::ProvisionedUser;
    pub use opendash_services::domain::identity::UserFieldUpdates;
    pub use opendash_services::domain::projects::members::deactivate_by_workspace;
    pub use opendash_services::domain::projects::members::sync_active_role;
    pub use opendash_services::domain::tokens::issue_token;
    pub use opendash_services::domain::tokens::revoke_machine_token_by_hash;
    pub use opendash_services::domain::tokens::revoke_machine_tokens_by_workspace;
    pub use opendash_services::domain::tokens::revoke_runner_sessions_by_workspace;
    pub use opendash_services::domain::tokens::touch_api_token_last_used_by_token;
    pub use opendash_services::domain::tokens::touch_machine_token_last_used_by_hash;
    pub use opendash_services::domain::tokens::NewApiToken;
    pub use opendash_services::domain::workspaces::insert;
    pub use opendash_services::domain::workspaces::members::add_with_active;
    // Renamed: the flat `deactivate_by_workspace` is the projects twin
    // (UPDATE project_members); this one writes workspace_members.
    pub use opendash_services::domain::issue_assignment::list_project_runners;
    pub use opendash_services::domain::issue_assignment::resolve_pod_ref;
    pub use opendash_services::domain::issue_assignment::resolve_runner_ref;
    pub use opendash_services::domain::issue_assignment::runner_list_row_to_value;
    pub use opendash_services::domain::issue_assignment::ResolveError;
    pub use opendash_services::domain::issue_assignment::RunnerListParams;
    pub use opendash_services::domain::issue_assignment::RunnerListRow;
    pub use opendash_services::domain::workspaces::members::deactivate_by_workspace as deactivate_workspace_members_by_workspace;
    pub use opendash_services::domain::workspaces::members::deactivate_without_updated_by;
    pub use opendash_services::domain::workspaces::members::overwrite;
    pub use opendash_services::domain::workspaces::members::sync;
    pub use opendash_services::domain::workspaces::members::MemberOverwrite;
    pub use opendash_services::domain::workspaces::members::MemberSync;
    pub use opendash_services::domain::workspaces::members::NewMemberWithActive;
    pub use opendash_services::domain::workspaces::set_name;
    pub use opendash_services::domain::workspaces::NewWorkspace;
    pub use opendash_services::domain::WriteActor;
    pub use opendash_services::domain::WriteCtx;
    pub use opendash_services::domain::WriteScope;
}

/// Reads and render: issue shapes and serializers, workspace, project
/// and search models, and auth-session shapes. OVL-05 (PIDASHCONV-1543)
/// added the `opendash_services::read` root API here item for item.
pub mod read {
    pub use opendash_api::v1_projects::handlers_project::render_project;
    pub use opendash_api::v1_projects::handlers_project::Denial;
    pub use opendash_api::v1_projects::handlers_project::ReadAnnotations;
    pub use opendash_services::app_issues::pr_links::attach_pull_request;
    pub use opendash_services::app_issues::pr_links::AttachError;
    pub use opendash_services::app_issues::pr_links::CreatePrLinkOutcome;
    pub use opendash_services::app_issues::pr_links::InstallationRow;
    pub use opendash_services::app_issues::pr_links::InvalidPullRequestURL;
    pub use opendash_services::app_issues::pr_links::IssueNotFound;
    pub use opendash_services::app_issues::pr_links::NewPrLink;
    pub use opendash_services::app_issues::pr_links::NewReviewLink;
    pub use opendash_services::app_issues::pr_links::PrLinkRow;
    pub use opendash_services::app_issues::pr_links::PrLinksStore;
    pub use opendash_services::app_issues::pr_links::PullRequestAlreadyLinked;
    pub use opendash_services::app_issues::pr_links::ReviewLinkRow;
    pub use opendash_services::app_issues::pr_links::ReviewMirrorFields;
    pub use opendash_services::app_issues::pr_links::StoreError;
    pub use opendash_services::app_issues::pr_links::INSTALLATION_LOOKUP_SQL;
    pub use opendash_services::app_issues::pr_links::ISSUE_EXISTS_SQL;
    pub use opendash_services::app_issues::pr_links::PR_LINK_INSERT_SQL;
    pub use opendash_services::app_issues::pr_links::PR_LINK_LOOKUP_SQL;
    pub use opendash_services::app_issues::pr_links::PR_LINK_SOFT_DELETE_SQL;
    pub use opendash_services::app_issues::pr_links::REVIEW_LINK_INSERT_SQL;
    pub use opendash_services::app_issues::pr_links::REVIEW_LINK_LOOKUP_SQL;
    pub use opendash_services::app_issues::pr_links::REVIEW_LINK_SOFT_DELETE_SQL;
    pub use opendash_services::app_issues::pr_links::REVIEW_LINK_UPDATE_SQL;
    pub use opendash_services::app_issues::repoint_sql;
    pub use opendash_services::app_issues::serialize_iso_datetime;
    pub use opendash_services::app_issues::serializers_create::DEFAULT_ASSIGNEE_EXISTS_SQL;
    pub use opendash_services::app_issues::serializers_create::STATE_EXISTS_SQL;
    pub use opendash_services::app_issues::serializers_detail::serialize_drf_datetime; // also imported by the overlay as `opendash_services::app_issues::serialize_drf_datetime`.
    pub use opendash_services::app_issues::RepointTarget;
    pub use opendash_services::app_issues::ASSIGNEE_IDS_SQL;
    pub use opendash_services::app_issues::ASSIGNEE_PRUNE_SQL;
    pub use opendash_services::app_issues::ASSIGNEE_REPOINT_SQL;
    pub use opendash_services::app_issues::CHILDREN_DETACH_SQL;
    pub use opendash_services::app_issues::COMMENT_IDS_SQL;
    pub use opendash_services::app_issues::CYCLE_DELETE_SQL;
    pub use opendash_services::app_issues::DESCRIPTION_IDS_SQL;
    pub use opendash_services::app_issues::LABEL_DELETE_SQL;
    pub use opendash_services::app_issues::LABEL_IDS_SQL;
    pub use opendash_services::app_issues::MODULE_DELETE_SQL;
    pub use opendash_services::app_issues::RELATION_DELETE_SQL;
    pub use opendash_services::app_issues::REPOINT_ORDER;
    pub use opendash_services::app_issues::SEQUENCE_CREATE_SQL;
    pub use opendash_services::app_issues::SEQUENCE_DETACH_SQL;
    pub use opendash_services::app_issues::SOURCE_ISSUE_LOCK_SQL;
    pub use opendash_services::app_project::queries::normalize_resolve_identifier;
    pub use opendash_services::app_views_search::fts;
    pub use opendash_services::app_workspace::models_user::profile;
    pub use opendash_services::app_workspace::models_user::user;
    pub use opendash_services::app_workspace::models_workspace::workspace;
    pub use opendash_services::app_workspace::models_workspace::workspace_member;
    pub use opendash_services::app_workspace::tasks::workspace_seed_emit;
    pub use opendash_services::app_workspace::tasks::WORKSPACE_SEED_TASK;
    pub use opendash_services::auth_session::password::drf_datetime;
    pub use opendash_services::auth_session::shapes::base_host; // also imported by the overlay as `opendash_services::auth_session::base_host`.
    pub use opendash_services::auth_session::shapes::HostSettings; // also imported by the overlay as `opendash_services::auth_session::HostSettings`.
    pub use opendash_services::read::comment_is_synced;
    pub use opendash_services::read::comment_url;
    pub use opendash_services::read::decode_issue;
    pub use opendash_services::read::expand_estimate_point;
    pub use opendash_services::read::expand_parent;
    pub use opendash_services::read::expand_project;
    pub use opendash_services::read::expand_state;
    pub use opendash_services::read::expand_user;
    pub use opendash_services::read::expand_workspace;
    pub use opendash_services::read::fetch_asset;
    pub use opendash_services::read::fetch_assignee_ids;
    pub use opendash_services::read::fetch_assignee_rows;
    pub use opendash_services::read::fetch_blocker_rows;
    pub use opendash_services::read::fetch_blocker_summary;
    pub use opendash_services::read::fetch_comment_direct;
    pub use opendash_services::read::fetch_comment_list_ascending;
    pub use opendash_services::read::fetch_comment_list_rows;
    pub use opendash_services::read::fetch_expanded_labels;
    pub use opendash_services::read::fetch_grouped_rows;
    pub use opendash_services::read::fetch_issue_for_write;
    pub use opendash_services::read::fetch_label_ids;
    pub use opendash_services::read::fetch_live_relation_ids;
    pub use opendash_services::read::fetch_pr_detail_row;
    pub use opendash_services::read::fetch_pr_link_by_id;
    pub use opendash_services::read::fetch_pr_link_list;
    pub use opendash_services::read::fetch_profile;
    pub use opendash_services::read::fetch_project_rows;
    pub use opendash_services::read::fetch_state_columns;
    pub use opendash_services::read::fetch_user;
    pub use opendash_services::read::fetch_workpad;
    pub use opendash_services::read::fetch_workpad_by_id;
    pub use opendash_services::read::is_user_active;
    pub use opendash_services::read::render_actor_detail;
    pub use opendash_services::read::render_comment;
    pub use opendash_services::read::render_comment_reaction_row;
    pub use opendash_services::read::render_current_instance;
    pub use opendash_services::read::render_decoded;
    pub use opendash_services::read::render_decoded_with_run;
    pub use opendash_services::read::render_state;
    pub use opendash_services::read::render_write_response;
    pub use opendash_services::read::render_write_response_as;
    pub use opendash_services::read::requested_names;
    pub use opendash_services::read::resolve_workpad_state;
    pub use opendash_services::read::search_issues;
    pub use opendash_services::read::search_issues_statement;
    pub use opendash_services::read::state_row_from;
    pub use opendash_services::read::workpad_stripped;
    pub use opendash_services::read::workspace_of;
    pub use opendash_services::read::workspace_row;
    pub use opendash_services::read::workspace_slug;
    // PIDASHCONV-1723: dispatch_wait render seam for MCP pidash_get_issue
    // (design §14.3). Overlay calls fetch_active_dispatch_run then
    // build_dispatch_wait with the viewer for `releasable`.
    pub use opendash_services::domain::issue_assignment::build_dispatch_wait;
    pub use opendash_services::domain::issue_assignment::dedicated_refusal_body;
    // PIDASHCONV-1724: by-id sibling so the overlay can build the
    // refusal body from an issue id without naming an issues::Model.
    pub use opendash_services::domain::issue_assignment::dedicated_refusal_body_by_id;
    pub use opendash_services::domain::issue_assignment::fetch_active_dispatch_run;
    pub use opendash_services::domain::issue_assignment::RunWaitInputs;
    pub use opendash_services::read::ActiveRunOptions;
    pub use opendash_services::read::ActiveRunRender;
    pub use opendash_services::read::ActorDetailView;
    pub use opendash_services::read::AssetRow;
    pub use opendash_services::read::BlockerRows;
    pub use opendash_services::read::CommentDbRow;
    pub use opendash_services::read::CommentReactionView;
    pub use opendash_services::read::CommentRow;
    pub use opendash_services::read::CommentView;
    pub use opendash_services::read::DbError;
    pub use opendash_services::read::DecodedComment;
    pub use opendash_services::read::DecodedIssue;
    pub use opendash_services::read::Error;
    pub use opendash_services::read::IssueFlatView;
    pub use opendash_services::read::IssueSearchParams;
    pub use opendash_services::read::IssueSearchRow;
    pub use opendash_services::read::IssueSearchSort;
    pub use opendash_services::read::IssueSearchStatus;
    pub use opendash_services::read::OwnedAssigneeRow;
    pub use opendash_services::read::OwnedRelationItem;
    pub use opendash_services::read::PrLinkDbRow;
    pub use opendash_services::read::ProfileRow;
    pub use opendash_services::read::ProjectLiteView;
    pub use opendash_services::read::RenderRequest;
    pub use opendash_services::read::StateRow;
    pub use opendash_services::read::StateRowTuple;
    pub use opendash_services::read::UserShape;
    pub use opendash_services::read::WorkpadDbRow;
    pub use opendash_services::read::WorkspaceLiteView;
    pub use opendash_services::read::WriteProject;
    pub use opendash_services::read::COMMENT_COLUMNS;
    pub use opendash_services::read::ISSUE_EXTRA_COLS;
    pub use opendash_services::read::ISSUE_SELECT_COLS;
    pub use opendash_services::v1_projects::ser_workflow::state_base_map;
    pub use opendash_services::v1_work_items::shape_issue;
    pub use opendash_services::v1_work_items::shape_issue::issue_url;
    pub use opendash_services::v1_work_items::shape_issue::plan_create;
    pub use opendash_services::v1_work_items::shape_issue::render_issue;
    pub use opendash_services::v1_work_items::shape_issue::run_validate;
    pub use opendash_services::v1_work_items::shape_issue::web_base_url;
    pub use opendash_services::v1_work_items::shape_issue::BlockerSummary;
    pub use opendash_services::v1_work_items::shape_issue::CreatePlan;
    pub use opendash_services::v1_work_items::shape_issue::DescriptionHtmlFacts;
    pub use opendash_services::v1_work_items::shape_issue::HtmlCheck;
    pub use opendash_services::v1_work_items::shape_issue::HtmlOutcome;
    pub use opendash_services::v1_work_items::shape_issue::IssueRow;
    pub use opendash_services::v1_work_items::shape_issue::RenderError;
    pub use opendash_services::v1_work_items::shape_issue::RepresentationInput;
    pub use opendash_services::v1_work_items::shape_issue::SummaryItem;
    pub use opendash_services::v1_work_items::shape_issue::ValidateError;
    pub use opendash_services::v1_work_items::shape_issue::ValidateInput;
    pub use opendash_services::v1_work_items::shape_labels::render_workpad;
    pub use opendash_services::v1_work_items::shape_labels::validate_workpad_write;
    pub use opendash_services::v1_work_items::shape_labels::WorkpadRow;
    pub use opendash_services::v1_work_items::shape_labels::WorkpadWriteInput;
    pub use opendash_services::v1_work_items::shape_social::render_comment_value;
    pub use opendash_services::v1_work_items::shape_social::SocialRenderError;
    pub use opendash_types::v1_assets::file_asset::asset_url;
    pub use opendash_types::v1_assets::file_asset::is_description_asset_type;
}

/// Operational flows: orchestration, dispatch tools, runners, the
/// scheduler, user settings, and cloud ops commands.
pub mod ops {
    pub use opendash_db::runner_sessions::outbox::OutboxError;
    pub use opendash_jobs::orchestration::complete_project_move_handoff_inline;
    pub use opendash_jobs::orchestration::drain_publish_effects;
    pub use opendash_jobs::orchestration::fire_pending_entry;
    pub use opendash_jobs::orchestration::pending_entry_ticker_for;
    pub use opendash_jobs::orchestration::post_run_orchestration;
    pub use opendash_jobs::orchestration::post_run_orchestration_in_tx;
    pub use opendash_jobs::orchestration::run_work_item_id;
    pub use opendash_jobs::orchestration::HandoffInlineDeps;
    pub use opendash_jobs::orchestration::HandoffStore;
    pub use opendash_jobs::runner_enroll::bounce_issue_for_revoke;
    pub use opendash_jobs::runner_enroll::fire_revoke_bundle;
    pub use opendash_jobs::runner_enroll::overlay_store_deps;
    pub use opendash_jobs::runner_enroll::recreate_issue_for_revoke;
    pub use opendash_jobs::runner_enroll::revoke as runners_revoke; // renamed: `revoke` is the services revoke module.
    pub use opendash_jobs::runner_enroll::RevokeBundle;
    pub use opendash_jobs::runner_enroll::RevokeCollected;
    pub use opendash_jobs::runner_enroll::RevokeCtx;
    pub use opendash_jobs::runner_enroll::RevokeEffect;
    pub use opendash_jobs::runner_enroll::RevokeFireError;
    pub use opendash_jobs::runner_enroll::RevokeScope;
    pub use opendash_jobs::runner_runs::emit_terminal_effects;
    pub use opendash_jobs::tasks_ticker::scan::emit_fire_tick;
    pub use opendash_ops::connect_primary;
    pub use opendash_ops::run;
    pub use opendash_ops::OpsCommand;
    pub use opendash_services::app_issues::SourceIssueRow;
    pub use opendash_services::domain::identity::agent_system_user_id;
    pub use opendash_services::domain::identity::GetAgentUserError;
    pub use opendash_services::domain::issue_create_sql::advisory_lock_key;
    pub use opendash_services::domain::issue_create_sql::py_stripped;
    pub use opendash_services::domain::issue_create_sql::saved_sequence_id;
    pub use opendash_services::domain::issue_create_sql::saved_sort_order;
    pub use opendash_services::domain::issue_create_sql::CREATE_ADVISORY_LOCK_SQL;
    pub use opendash_services::domain::issue_create_sql::CREATE_DEFAULT_POD_SQL;
    pub use opendash_services::domain::issue_create_sql::CREATE_SAVE_DEFAULT_STATE_SQL;
    pub use opendash_services::domain::issue_create_sql::CREATE_SAVE_FALLBACK_STATE_SQL;
    pub use opendash_services::domain::issue_create_sql::CREATE_SEQ_SCAN_SQL;
    pub use opendash_services::domain::issue_create_sql::CREATE_SORT_ORDER_MAX_SQL;
    pub use opendash_services::domain::issues::move_to_project;
    pub use opendash_services::domain::issues::CreationDeps;
    pub use opendash_services::domain::issues::MoveDomainOutcome;
    pub use opendash_services::domain::issues::MoveGuards;
    pub use opendash_services::domain::issues::MoveInput;
    pub use opendash_services::domain::issues::MoveOptions;
    pub use opendash_services::domain::issues::MovePostCommitHook;
    pub use opendash_services::domain::issues::MoveRejection;
    pub use opendash_services::integrations::adapters_github::ClientAuth;
    pub use opendash_services::integrations::adapters_github::GitHubAdapter;
    pub use opendash_services::integrations::adapters_github::GithubClient;
    pub use opendash_services::integrations::adapters_github::GithubError;
    pub use opendash_services::integrations::github_client::paginate_with;
    pub use opendash_services::integrations::github_client::LiveGithubClient;
    pub use opendash_services::integrations::github_client::PoolPrStore;
    pub use opendash_services::integrations::github_client::PrLinksSurface;
    pub use opendash_services::integrations::github_client::TransportContext;
    pub use opendash_services::integrations::github_client::TransportGuard;
    pub use opendash_services::ops::users::apply_user_save;
    pub use opendash_services::ops::users::new_user_token;
    pub use opendash_services::ops::users::random_color;
    pub use opendash_services::ops::users::UserSaveInput;
    pub use opendash_services::orchestration::blockers;
    pub use opendash_services::orchestration::blockers::has_open_blockers_sql;
    pub use opendash_services::orchestration::blockers::summary_list;
    pub use opendash_services::orchestration::blockers::summary_sql;
    pub use opendash_services::orchestration::blockers::BlockerRow;
    pub use opendash_services::orchestration::clock::create_ticker_sql;
    pub use opendash_services::orchestration::clock::effective_interval_seconds;
    pub use opendash_services::orchestration::clock::lock_ticker_sql;
    pub use opendash_services::orchestration::clock::reconcile;
    pub use opendash_services::orchestration::clock::ClockIssue;
    pub use opendash_services::orchestration::clock::ClockWrite;
    pub use opendash_services::orchestration::clock::ProjectClockPolicy;
    pub use opendash_services::orchestration::clock::CREATE_TICKER_PARAMS;
    pub use opendash_services::orchestration::clock::LOCK_TICKER_PARAMS;
    pub use opendash_services::orchestration::clock::SAVE_CLOCK_PARAMS;
    pub use opendash_services::orchestration::clock::SAVE_CLOCK_SQL;
    pub use opendash_services::orchestration::creation::fallback_creator_select;
    pub use opendash_services::orchestration::creation::latest_prior_run_sql;
    pub use opendash_services::orchestration::creation::map_run_view;
    pub use opendash_services::orchestration::creation::run_select_sql;
    pub use opendash_services::orchestration::creation::select_parent_for_next_run;
    pub use opendash_services::orchestration::creation::CreateDispatchRequest;
    pub use opendash_services::orchestration::creation::ParentCandidate;
    pub use opendash_services::orchestration::creation::RunView;
    pub use opendash_services::orchestration::creation::StateView;
    pub use opendash_services::orchestration::creation::PROJECT_SELECT_SQL;
    pub use opendash_services::orchestration::creation::TICKER_RESUME_SELECT_SQL;
    pub use opendash_services::orchestration::dispatch::LogLine;
    pub use opendash_services::orchestration::dispatch::LIVE_ASSIGNEE_CANDIDATES_SQL;
    pub use opendash_services::run_creation::LlmProfile;
    pub use opendash_services::runner_enroll::fire::fire_plan;
    pub use opendash_services::runner_enroll::fire::EffectBundle;
    pub use opendash_services::runner_enroll::fire::FireOp;
    pub use opendash_services::runner_enroll::revoke;
    pub use opendash_services::runner_enroll::revoke::RevokeError;
    pub use opendash_services::runner_enroll::revoke::RevokeOutcome;
    pub use opendash_services::runner_enroll::revoke::RevokeStore;
    pub use opendash_services::runner_runs::chat::next_event_seq;
    pub use opendash_services::runner_runs::chat::next_message_seq;
    pub use opendash_services::runner_runs::finalization;
    pub use opendash_services::runner_runs::LifecycleEffect;
    pub use opendash_services::runner_runs::SetValue;
    pub use opendash_services::runner_sessions::live_drains::drain_for_runner_by_id;
    pub use opendash_services::runner_sessions::live_drains::drain_pod_by_id;
    pub use opendash_services::runner_sessions::live_drains::DrainError;
    pub use opendash_services::runner_sessions::live_drains::PoolPubsubStore;
    pub use opendash_services::runner_sessions::pubsub::send_to_runner;
    pub use opendash_services::scheduler::builtins;
    pub use opendash_services::scheduler::builtins::seed_builtin_schedulers;
    pub use opendash_services::user_settings::base_settings_schema;
    pub use opendash_services::user_settings::default_for;
    pub use opendash_services::user_settings::extend_settings_schema;
    pub use opendash_services::user_settings::get_setting;
    pub use opendash_services::user_settings::merge_settings;
    pub use opendash_services::user_settings::validate_settings_patch;
    pub use opendash_services::user_settings::CeUserSettings;
    pub use opendash_services::user_settings::SettingsSchema;
    pub use opendash_services::user_settings::UserSettingsSchema;
    pub use opendash_services::v1_projects::tasks::model_activity_kwargs;
    pub use opendash_services::v1_work_items::tasks::issue_activity_kwargs;
    pub use opendash_types::orchestration::stage_runs_automatically;
    pub use opendash_types::orchestration::StageSwitches;
    pub use opendash_types::orchestration::StateRef;
    pub use opendash_types::orchestration::TickerDecision;
    pub use opendash_types::orchestration::TickerEvent;
    pub use opendash_types::runner_runs::AgentRunStatus;
    pub use opendash_types::runner_runs::AgentRunTrigger;
    pub use opendash_types::runner_runs::TERMINAL_RUN_STATUSES;
}

/// Public domain-write hooks: OSS's own side effects for any caller of
/// `operations::*` and the domain writes (OVL-16, PIDASHCONV-1660).
/// [`HookDeps`] is the one bundle (pool, settings, seams, drains, queue
/// sink); it hands out the transition / enqueue / move hooks and the
/// [`operations::Deps`][crate::operations::Deps] that installs the first
/// two, so an overlay caller gets exactly the side effects the v1
/// endpoint gets with no hook code of its own.
pub mod hooks {
    pub use opendash_jobs::hooks::EnqueueHook;
    pub use opendash_jobs::hooks::HookDeps;
    pub use opendash_jobs::hooks::LivePodDrain;
    pub use opendash_jobs::hooks::MoveHook;
    pub use opendash_jobs::hooks::OutboxTaskSink;
    pub use opendash_jobs::hooks::QueuePublishDrain;
    pub use opendash_jobs::hooks::QueueTerminalEffectsDrain;
    pub use opendash_jobs::hooks::TaskSink;
    pub use opendash_jobs::hooks::TerminalEffectsDrain;
    pub use opendash_jobs::hooks::TransitionHook;
    pub use opendash_jobs::issue_transition::PodDrain;
    pub use opendash_jobs::issue_transition::PublishEffectsDrain;
    // PIDASHCONV-1724: transition outcome visibility for pidash_update_issue
    // (dispatched_run_id / run_refusal). The overlay wraps IssueTransitionHook
    // in a recording decorator and reads these types after operations::issues::update
    // fires; FireRequest is the fire input, FireOutcome the fire output, and
    // TransitionOutcome carries created_run / reason.
    pub use opendash_services::domain::activity::TaskEnqueueHook;
    pub use opendash_services::domain::transition::IssueTransitionHook;
    pub use opendash_services::orchestration::entries::{FireOutcome, FireRequest};
    pub use opendash_types::orchestration::TransitionOutcome;
}

/// The serializer step of the v1 write endpoints: validate the payload,
/// apply defaults, save through `domain::*`, render the response
/// (OVL-14, PIDASHCONV-1649). One submodule per endpoint group; the v1
/// handlers are thin callers of the same functions, and overlay tools
/// (notably MCP) call them instead of re-porting the serializers.
pub mod operations {
    pub use opendash_services::operations::comments;
    pub use opendash_services::operations::issues;
    pub use opendash_services::operations::pull_requests;
    pub use opendash_services::operations::relations;
    pub use opendash_services::operations::requested_data_text;
    pub use opendash_services::operations::requested_data_value;
    // NEWPIDASH-37: api-backed (the scheduler cores live in `opendash_api`),
    // same contract as the services-backed submodules.
    pub use opendash_api::v1_schedulers::service as schedulers;
    pub use opendash_services::operations::workpad;
    pub use opendash_services::operations::Deps;
    pub use opendash_services::operations::Error;
    pub use opendash_services::operations::Outcome;
}

/// HTTP and Python-compat plumbing: the serializer kernel, `py_*`
/// repr/format helpers, response headers, CSRF/token/session auth,
/// and OAuth provider helpers. OVL-04 (PIDASHCONV-1542) added the
/// `opendash_compat` canonical modules below.
pub mod compat {
    pub use opendash_api::auth_oauth::oauth_google::is_secure_request;
    pub use opendash_api::auth_session::password::password_routes;
    pub use opendash_api::auth_session::render_csrf_failure;
    pub use opendash_api::license::json_response;
    pub use opendash_api::license::MODEL_BACKEND;
    pub use opendash_api::middleware::RequestSession;
    pub use opendash_api::middleware::SessionHandle;
    pub use opendash_api::response_headers::header_value;
    pub use opendash_api::response_headers::iri_to_uri;
    pub use opendash_api::runner_runs::run_endpoints::drain_lifecycle_effects;
    pub use opendash_api::runner_runs::LivePorts;
    pub use opendash_api::runner_runs::PortError;
    pub use opendash_api::runner_runs::RunnerPorts;
    pub use opendash_api::serializer::render_datetime;
    pub use opendash_api::serializer::render_datetime_in;
    pub use opendash_api::space::sanitize::sanitize_html;
    pub use opendash_api::space::sanitize::strip_tags;
    pub use opendash_api::space::sanitize::Sanitize;
    pub use opendash_api::v1_work_items::handlers_actions::dispatch_deps_for_ids;
    pub use opendash_api::v1_work_items::handlers_actions::gate_fn;
    pub use opendash_api::v1_work_items::handlers_actions::profile_fn;
    pub use opendash_api::v1_work_items::handlers_actions::LiveMatcher;
    pub use opendash_api::v1_work_items::handlers_core::lxml_roundtrip;
    pub use opendash_auth::csrf;
    pub use opendash_auth::csrf::check_token_format;
    pub use opendash_auth::csrf::mask_secret;
    pub use opendash_auth::csrf::mask_secret_with;
    pub use opendash_auth::csrf::new_secret;
    pub use opendash_auth::csrf::tokens_match;
    pub use opendash_auth::csrf::unmask_token;
    pub use opendash_auth::csrf::CsrfError;
    pub use opendash_auth::csrf::CSRF_TOKEN_LENGTH;
    pub use opendash_auth::session::cookie_value;
    pub use opendash_auth::session::http_date;
    pub use opendash_auth::token::classify_token;
    pub use opendash_auth::token::hash_token;
    pub use opendash_auth::token::validate_api_token;
    pub use opendash_auth::token::validate_machine_token_static;
    pub use opendash_auth::token::ApiTokenRow;
    pub use opendash_auth::token::MachineTokenRow;
    pub use opendash_auth::token::TokenKind;
    pub use opendash_auth::token::API_KEY_HEADER;
    pub use opendash_compat::datetime;
    pub use opendash_compat::db;
    pub use opendash_compat::filter;
    pub use opendash_compat::html;
    pub use opendash_compat::http;
    // Moved from `opendash_api::license` by OVL-04 (same value, canonical home).
    pub use opendash_compat::http::SESSION_AUTH_HASH_SALT;
    pub use opendash_compat::py;
    pub use opendash_compat::response;
    pub use opendash_compat::validate;
    pub use opendash_jobs::json_compact::write_compact_array;
    pub use opendash_jobs::json_compact::write_compact_map;
    pub use opendash_jobs::py_repr;
    pub use opendash_jobs::pyformat::dict_repr;
    pub use opendash_jobs::pyformat::py_str_or_empty;
    pub use opendash_services::auth_oauth::providers::json_truthy;
    pub use opendash_services::auth_oauth::providers::quote_plus;
    pub use opendash_services::auth_oauth::providers::urlencode;
}

/// Assistant runtime: the turn pipeline, the model runtime,
/// crypto/MCP/title/SSRF helpers, and assistant config + event stores.
/// OVL-07 (PIDASHCONV-1545) added the live engine steps, the history
/// codec, the config/probe/retry services, and the remaining event
/// shapes.
pub mod assistant {
    pub use opendash_api::assistant::agent_profile::is_desktop_from_extension;
    pub use opendash_api::assistant::common::actor;
    pub use opendash_api::assistant::common::base_url_blocked;
    pub use opendash_api::assistant::common::body_get;
    pub use opendash_api::assistant::common::crypto_config;
    pub use opendash_api::assistant::common::crypto_config_from_settings;
    pub use opendash_api::assistant::common::crypto_failure;
    pub use opendash_api::assistant::common::decrypt_api_key;
    pub use opendash_api::assistant::common::encrypt_api_key;
    pub use opendash_api::assistant::common::isoformat;
    pub use opendash_api::assistant::common::ok_false;
    pub use opendash_api::assistant::common::ok_false_detail;
    pub use opendash_api::assistant::common::ok_true;
    pub use opendash_api::assistant::common::parse_body;
    pub use opendash_api::assistant::common::pool_of;
    pub use opendash_api::assistant::common::py_scalar_display;
    pub use opendash_api::assistant::common::request_content_type;
    pub use opendash_api::assistant::common::run_char_field;
    pub use opendash_api::assistant::common::validate_choice;
    pub use opendash_api::assistant::common::validate_django_url;
    pub use opendash_api::assistant::common::BodyField;
    pub use opendash_api::assistant::common::BodyMap;
    pub use opendash_api::assistant::common::CharFieldRules;
    pub use opendash_api::assistant::common::Failure;
    pub use opendash_api::assistant::common::ParsedBody;
    pub use opendash_api::assistant::events::py_dumps;
    pub use opendash_api::assistant::governor;
    pub use opendash_api::assistant::governor::Governor;
    pub use opendash_api::assistant::kms::HttpKmsTransport;
    pub use opendash_api::assistant::llm_config::validate_put;
    pub use opendash_api::assistant::model_seam::CeAssistantSeam;
    pub use opendash_api::assistant::throttles;
    pub use opendash_api::assistant::throttles::spec_for;
    pub use opendash_api::assistant::throttles::ThrottlePoint;
    pub use opendash_api::assistant::throttles::ThrottleSpec;
    pub use opendash_api::assistant::throttles::Throttled;
    pub use opendash_api::assistant::throttles::LLM_TEST_THROTTLE;
    pub use opendash_api::turn::live::create_message;
    pub use opendash_api::turn::live::mcp_max_servers;
    pub use opendash_api::turn::live::mcp_timeouts;
    pub use opendash_api::turn::live::publish_event;
    pub use opendash_api::turn::live::LiveStream;
    pub use opendash_api::turn::live::LiveToolset;
    pub use opendash_api::turn::live::LiveTurnSeam;
    pub use opendash_api::turn::live::LAST_ASSISTANT_ROW_SQL;
    pub use opendash_api::turn::live::MARK_CUT_OFF_SQL;
    pub use opendash_api::turn::mcp_client::CallResult;
    pub use opendash_api::turn::mcp_client::McpContent;
    pub use opendash_api::turn::mcp_client::McpError;
    pub use opendash_api::turn::mcp_client::McpToolDef;
    pub use opendash_api::turn::mcp_client::McpValue;
    pub use opendash_api::turn::mcp_client::ResilientSession;
    pub use opendash_db::assistant::event_queries::decode_history_blobs;
    pub use opendash_db::assistant::event_queries::history_limit;
    pub use opendash_db::assistant::event_queries::load_history_sql;
    pub use opendash_db::assistant::event_queries::message_envelope_json;
    pub use opendash_db::assistant::event_queries::next_event_seq_sql;
    pub use opendash_db::assistant::event_queries::next_message_seq_sql;
    pub use opendash_db::assistant::event_queries::publish_frame;
    pub use opendash_db::assistant::event_queries::serialize_event_json;
    pub use opendash_db::assistant::event_queries::truncate_kind;
    pub use opendash_db::assistant::event_queries::EventParts;
    pub use opendash_db::assistant::event_queries::MessageParts;
    pub use opendash_db::assistant::event_queries::HISTORY_STATUS;
    pub use opendash_db::assistant::models::assistant_mcp_server;
    pub use opendash_db::assistant::models::assistant_mcp_server::AssistantMCPServer;
    pub use opendash_db::assistant::models::has_secret;
    pub use opendash_db::assistant::models::user_llm_config;
    pub use opendash_db::assistant::models::user_llm_config::UserLLMConfig;
    pub use opendash_db::assistant::models::ThreadKind;
    pub use opendash_jobs::assistant::register_assistant_tasks;
    pub use opendash_jobs::assistant::register_turn_handler;
    pub use opendash_jobs::assistant::run_turn::cancel_key;
    pub use opendash_jobs::assistant::run_turn::cancel_turn_update;
    pub use opendash_jobs::assistant::run_turn::clear_active_turn_update;
    pub use opendash_jobs::assistant::run_turn::context_eligible;
    pub use opendash_jobs::assistant::run_turn::drive_turn;
    pub use opendash_jobs::assistant::run_turn::lock_turn_select;
    pub use opendash_jobs::assistant::run_turn::mark_running_update;
    pub use opendash_jobs::assistant::run_turn::skipped_payload;
    pub use opendash_jobs::assistant::run_turn::thread_lock_select;
    pub use opendash_jobs::assistant::run_turn::truncate_code;
    pub use opendash_jobs::assistant::run_turn::truncate_detail;
    pub use opendash_jobs::assistant::run_turn::DriveResult;
    pub use opendash_jobs::assistant::run_turn::ModelError;
    pub use opendash_jobs::assistant::run_turn::SeamError;
    pub use opendash_jobs::assistant::run_turn::SkippedServer;
    pub use opendash_jobs::assistant::run_turn::ToolsetHandle;
    pub use opendash_jobs::assistant::run_turn::TurnContext;
    pub use opendash_jobs::assistant::run_turn::TurnSeam;
    pub use opendash_jobs::assistant::run_turn::TurnUsage;
    pub use opendash_jobs::assistant::run_turn::EVENT_ASSISTANT_DELTA;
    pub use opendash_jobs::assistant::run_turn::EVENT_MESSAGE_COMPLETED;
    pub use opendash_jobs::assistant::run_turn::EVENT_MESSAGE_CREATED;
    pub use opendash_jobs::assistant::run_turn::EVENT_TOOL_SERVERS_SKIPPED;
    pub use opendash_jobs::assistant::run_turn::EVENT_TURN_CANCELLED;
    pub use opendash_jobs::assistant::run_turn::EVENT_TURN_COMPLETED;
    pub use opendash_jobs::assistant::run_turn::EVENT_TURN_FAILED;
    pub use opendash_jobs::assistant::run_turn::EVENT_TURN_STARTED;
    pub use opendash_jobs::assistant::run_turn::KIND_ASSISTANT;
    pub use opendash_jobs::assistant::run_turn::KIND_ERROR;
    pub use opendash_jobs::assistant::run_turn::MSG_CANCELLED;
    pub use opendash_jobs::assistant::run_turn::MSG_COMPLETED;
    pub use opendash_jobs::assistant::run_turn::MSG_FAILED;
    pub use opendash_jobs::assistant::run_turn::MSG_STREAMING;
    pub use opendash_jobs::assistant::run_turn::TABLE_EVENT;
    pub use opendash_jobs::assistant::run_turn::TABLE_MESSAGE;
    pub use opendash_jobs::assistant::run_turn::TURN_HARD_LIMIT_SECS;
    pub use opendash_jobs::assistant::run_turn::TURN_SOFT_LIMIT_SECS;
    pub use opendash_jobs::assistant::RUN_TURN_TASK;
    pub use opendash_jobs::assistant::SWEEP_TASK;
    pub use opendash_jobs::cloud_agent::errors::classify_provider_error;
    pub use opendash_jobs::cloud_agent::errors::BYOK;
    pub use opendash_jobs::cloud_agent::history::dump_blob;
    pub use opendash_jobs::cloud_agent::history::dump_message;
    pub use opendash_jobs::cloud_agent::history::now_stamp;
    pub use opendash_jobs::cloud_agent::history::parse_blob;
    pub use opendash_jobs::cloud_agent::history::parse_retry_details;
    pub use opendash_jobs::cloud_agent::history::retry_message;
    pub use opendash_jobs::cloud_agent::history::CodecError;
    pub use opendash_jobs::cloud_agent::history::RetryErrorDetail;
    pub use opendash_jobs::cloud_agent::history::RetryLocSeg;
    pub use opendash_jobs::cloud_agent::history::RunIds;
    pub use opendash_jobs::cloud_agent::history::TurnFinish;
    pub use opendash_jobs::cloud_agent::history::TurnMessage;
    pub use opendash_jobs::cloud_agent::history::TurnOutcome;
    pub use opendash_jobs::cloud_agent::history::TurnRequestPart;
    pub use opendash_jobs::cloud_agent::history::TurnResponsePart;
    pub use opendash_jobs::cloud_agent::history::TurnRetryContent;
    pub use opendash_jobs::cloud_agent::history::TurnState;
    pub use opendash_jobs::cloud_agent::keys::KeyResolver;
    pub use opendash_jobs::cloud_agent::provider::Lane;
    pub use opendash_jobs::cloud_agent::provider::ProviderError;
    pub use opendash_jobs::cloud_agent::AgentError;
    pub use opendash_jobs::cloud_agent::StreamItem;
    pub use opendash_jobs::integrations::github_app::github_headers;
    pub use opendash_jobs::integrations::github_app::installation_token;
    pub use opendash_jobs::integrations::github_app::GithubAppContext;
    pub use opendash_jobs::integrations::github_app::GithubFailure;
    pub use opendash_jobs::integrations::github_app::GithubHeadersError;
    pub use opendash_jobs::integrations::github_app::GithubRestClient;
    pub use opendash_jobs::integrations::github_app::CLIENT_USER_AGENT;
    pub use opendash_services::assistant::config::delete_config;
    pub use opendash_services::assistant::config::fetch_llm_config_full;
    pub use opendash_services::assistant::config::get_config;
    pub use opendash_services::assistant::config::put_config;
    pub use opendash_services::assistant::config::ConfigDeps;
    pub use opendash_services::assistant::config::ConfigError;
    pub use opendash_services::assistant::config::LlmConfigFullRow;
    pub use opendash_services::assistant::config::LlmConfigRow;
    pub use opendash_services::assistant::config::ValidatedPut;
    pub use opendash_services::assistant::crypto;
    pub use opendash_services::assistant::crypto::decrypt;
    pub use opendash_services::assistant::crypto::encrypt;
    pub use opendash_services::assistant::crypto::CryptoConfig;
    pub use opendash_services::assistant::crypto::CryptoError;
    pub use opendash_services::assistant::crypto::KmsTransport;
    pub use opendash_services::assistant::crypto::KmsTransportError;
    pub use opendash_services::assistant::llm;
    pub use opendash_services::assistant::llm::resolve_byok_model;
    pub use opendash_services::assistant::llm::ModelRef;
    pub use opendash_services::assistant::mcp;
    pub use opendash_services::assistant::mcp::build_toolset_spec;
    pub use opendash_services::assistant::mcp::fetch_enabled_mcp_servers;
    pub use opendash_services::assistant::mcp::to_server_row;
    pub use opendash_services::assistant::mcp::EnabledMcpServerRow;
    pub use opendash_services::assistant::mcp::ResilientState;
    pub use opendash_services::assistant::mcp::ToolsetSpec;
    pub use opendash_services::assistant::probe::ca_bundle_path;
    pub use opendash_services::assistant::probe::classify_probe;
    pub use opendash_services::assistant::probe::probe_provider;
    pub use opendash_services::assistant::probe::ProbeOutcome;
    pub use opendash_services::assistant::retry::retry_after_seconds;
    pub use opendash_services::assistant::retry::should_retry_status;
    pub use opendash_services::assistant::retry::sleep_for_retry;
    pub use opendash_services::assistant::retry::INITIAL_RETRY_DELAY_SECS;
    pub use opendash_services::assistant::retry::MAX_RETRIES;
    pub use opendash_services::assistant::retry::MAX_RETRY_DELAY_SECS;
    pub use opendash_services::assistant::retry::RETRY_AFTER_MAX_SECS;
    pub use opendash_services::assistant::seams::opendash_agent_credential_for_user;
    pub use opendash_services::assistant::ssrf::is_blocked;
    pub use opendash_services::assistant::ssrf::SystemResolver;
    pub use opendash_services::assistant::title::clean_title;
    pub use opendash_services::assistant::title::content_to_text;
    pub use opendash_services::assistant::title::strip_reasoning_blocks;
    pub use opendash_services::assistant::title::TITLE_MAX_LEN;
    pub use opendash_services::assistant::title::TITLE_MAX_OUTPUT_TOKENS;
    pub use opendash_services::assistant::title::TITLE_SYSTEM_PROMPT;
    pub use opendash_services::domain::assistant::append_event;
    pub use opendash_services::domain::assistant::complete_turn;
    pub use opendash_services::domain::assistant::fail_turn;
    pub use opendash_services::domain::assistant::finalize_open_messages;
    pub use opendash_services::domain::assistant::prune_turn_deltas;
    pub use opendash_services::domain::assistant::NewEvent;
    pub use opendash_types::assistant::errors::AssistantError;
    pub use opendash_types::assistant::serializers;
    pub use opendash_types::assistant::serializers::PROVIDER_ANTHROPIC;
    pub use opendash_types::assistant::serializers::PROVIDER_OPENAI_COMPATIBLE;
}

/// Cloud agent: the chat engine (model loop, provider streaming,
/// usage limits, provider error classification). Added in P2 (agent
/// naming convention); the `assistant::*` re-exports above keep
/// compiling unchanged.
pub mod cloud_agent {
    pub use opendash_jobs::cloud_agent::agent::run_agent;
    pub use opendash_jobs::cloud_agent::agent::ToolCallOutcome;
    pub use opendash_jobs::cloud_agent::agent::ToolKind;
    pub use opendash_jobs::cloud_agent::agent::Toolset;
    pub use opendash_jobs::cloud_agent::agent::TurnAgentConfig;
    pub use opendash_jobs::cloud_agent::agent::TurnAgentOutcome;
    pub use opendash_jobs::cloud_agent::agent::TurnLoopError;
    pub use opendash_jobs::cloud_agent::errors::classify_provider_error;
    pub use opendash_jobs::cloud_agent::errors::provider_detail;
    pub use opendash_jobs::cloud_agent::errors::BYOK;
    pub use opendash_jobs::cloud_agent::errors::CODE_AUTH_FAILED;
    pub use opendash_jobs::cloud_agent::errors::CODE_MODEL_INVALID;
    pub use opendash_jobs::cloud_agent::errors::CODE_MODEL_UNAVAILABLE;
    pub use opendash_jobs::cloud_agent::errors::CODE_OUT_OF_CREDIT;
    pub use opendash_jobs::cloud_agent::errors::CODE_RATE_LIMITED;
    pub use opendash_jobs::cloud_agent::errors::CODE_SESSION_EXPIRED;
    pub use opendash_jobs::cloud_agent::errors::CODE_UNREACHABLE;
    pub use opendash_jobs::cloud_agent::errors::DETAIL_AUTH_FAILED;
    pub use opendash_jobs::cloud_agent::errors::DETAIL_MODEL_INVALID_SUFFIX;
    pub use opendash_jobs::cloud_agent::errors::DETAIL_MODEL_UNAVAILABLE_SUFFIX;
    pub use opendash_jobs::cloud_agent::errors::DETAIL_OUT_OF_CREDIT;
    pub use opendash_jobs::cloud_agent::errors::DETAIL_RATE_LIMITED;
    pub use opendash_jobs::cloud_agent::errors::DETAIL_SESSION_EXPIRED;
    pub use opendash_jobs::cloud_agent::errors::DETAIL_UNREACHABLE;
    pub use opendash_jobs::cloud_agent::errors::GATEWAY;
    pub use opendash_jobs::cloud_agent::history::dump_blob;
    pub use opendash_jobs::cloud_agent::history::dump_message;
    pub use opendash_jobs::cloud_agent::history::join_valid_blobs;
    pub use opendash_jobs::cloud_agent::history::now_stamp;
    pub use opendash_jobs::cloud_agent::history::parse_blob;
    pub use opendash_jobs::cloud_agent::history::parse_retry_details;
    pub use opendash_jobs::cloud_agent::history::retry_message;
    pub use opendash_jobs::cloud_agent::history::CodecError;
    pub use opendash_jobs::cloud_agent::history::RetryErrorDetail;
    pub use opendash_jobs::cloud_agent::history::RetryLocSeg;
    pub use opendash_jobs::cloud_agent::history::RunIds;
    pub use opendash_jobs::cloud_agent::history::TurnFinish;
    pub use opendash_jobs::cloud_agent::history::TurnMessage;
    pub use opendash_jobs::cloud_agent::history::TurnOutcome;
    pub use opendash_jobs::cloud_agent::history::TurnRequestPart;
    pub use opendash_jobs::cloud_agent::history::TurnResponsePart;
    pub use opendash_jobs::cloud_agent::history::TurnRetryContent;
    pub use opendash_jobs::cloud_agent::history::TurnState;
    pub use opendash_jobs::cloud_agent::keys::KeyFailure;
    pub use opendash_jobs::cloud_agent::keys::KeyResolver;
    pub use opendash_jobs::cloud_agent::provider::transform_anthropic_schema;
    pub use opendash_jobs::cloud_agent::provider::transform_openai_schema;
    pub use opendash_jobs::cloud_agent::provider::wire_tool_for;
    pub use opendash_jobs::cloud_agent::provider::wire_tools_for;
    pub use opendash_jobs::cloud_agent::provider::Finish;
    pub use opendash_jobs::cloud_agent::provider::Lane;
    pub use opendash_jobs::cloud_agent::provider::ProviderError;
    pub use opendash_jobs::cloud_agent::provider::ToolArgs;
    pub use opendash_jobs::cloud_agent::provider::ToolCall;
    pub use opendash_jobs::cloud_agent::provider::WireTool;
    pub use opendash_jobs::cloud_agent::provider::ANTHROPIC_BASE_URL;
    pub use opendash_jobs::cloud_agent::provider::ANTHROPIC_VERSION;
    pub use opendash_jobs::cloud_agent::provider::INVALID_JSON_KEY;
    pub use opendash_jobs::cloud_agent::provider::USER_AGENT;
    pub use opendash_jobs::cloud_agent::usage::check_before_request;
    pub use opendash_jobs::cloud_agent::usage::check_before_tool_call;
    pub use opendash_jobs::cloud_agent::usage::check_tokens;
    pub use opendash_jobs::cloud_agent::usage::LimitBreach;
    pub use opendash_jobs::cloud_agent::usage::ProviderTable;
    pub use opendash_jobs::cloud_agent::usage::ProviderTableError;
    pub use opendash_jobs::cloud_agent::usage::RequestUsage;
    pub use opendash_jobs::cloud_agent::usage::RunUsage;
    pub use opendash_jobs::cloud_agent::usage::UsageLimits;
    pub use opendash_jobs::cloud_agent::usage::UsageNumber;
    pub use opendash_jobs::cloud_agent::usage_table::load;
    pub use opendash_jobs::cloud_agent::usage_table::UsageDocument;
    pub use opendash_jobs::cloud_agent::usage_table::UsageTableError;
    pub use opendash_jobs::cloud_agent::validation::unknown_tool_content;
    pub use opendash_jobs::cloud_agent::AgentError;
    pub use opendash_jobs::cloud_agent::StreamItem;
}

/// Worker, queue and task registry: handler registration, schedules,
/// and task-name constants.
pub mod jobs {
    pub use opendash_jobs::default_schedule;
    // P4: extra_toolsets_allowed died with the retired plane.
    pub use opendash_jobs::integrations::git_sync::TASK_NAMES as GIT_SYNC_TASK_NAMES; // renamed: TASK_NAMES clashes across task modules.
    pub use opendash_jobs::integrations::github_signals::dispatch_completion_comment;
    pub use opendash_jobs::integrations::github_signals::dispatch_job;
    pub use opendash_jobs::integrations::github_signals::DispatchOutcome;
    pub use opendash_jobs::integrations::github_signals::DispatchTarget;
    pub use opendash_jobs::license::tasks::TASK_NAME;
    pub use opendash_jobs::loop_scan::TASK_NAMES as LOOP_SCAN_TASK_NAMES; // renamed: TASK_NAMES clashes across task modules.
    pub use opendash_jobs::orchestration::bounce_issue_no_eligible_runner;
    pub use opendash_jobs::orchestration::create_and_dispatch_run;
    pub use opendash_jobs::orchestration::dispatch_continuation_run;
    pub use opendash_jobs::orchestration::preflight_eligibility_or_bounce;
    pub use opendash_jobs::orchestration::runner_seams::complete_project_move_handoff_live;
    pub use opendash_jobs::orchestration::StoreDeps;
    pub use opendash_jobs::queue::enqueue;
    pub use opendash_jobs::queue::ensure_schema;
    pub use opendash_jobs::queue::ensure_schema_sql;
    pub use opendash_jobs::queue::JobRow;
    pub use opendash_jobs::queue::NewJob;
    pub use opendash_jobs::register_oss_handlers;
    pub use opendash_jobs::runner_runs::TASK_NAMES as RUNNER_RUNS_TASK_NAMES; // renamed: TASK_NAMES clashes across task modules.
    pub use opendash_jobs::scheduler::run_scheduler;
    pub use opendash_jobs::tasks_cleanup::deletion::SOFT_DELETE_TASK; // also imported by the overlay as `opendash_jobs::tasks_cleanup::SOFT_DELETE_TASK`.
    pub use opendash_jobs::tasks_cleanup::EXPORT_TASK_NAMES;
    pub use opendash_jobs::tasks_cleanup::RESTORE_TASK_NAME;
    pub use opendash_jobs::tasks_cleanup::TASK_DELETE_OLD_S3_LINK;
    pub use opendash_jobs::tasks_export::ANALYTIC_EXPORT_TASK;
    pub use opendash_jobs::tasks_export::ISSUE_EXPORT_TASK;
    pub use opendash_jobs::tasks_mail::NOTIFICATIONS_TASK;
    pub use opendash_jobs::tasks_mail::SEND_EMAIL_NOTIFICATION_TASK;
    pub use opendash_jobs::tasks_mail::STACK_EMAIL_NOTIFICATION_TASK;
    pub use opendash_jobs::tasks_ticker::scan::SCAN_DUE_TICKERS_TASK;
    pub use opendash_jobs::tasks_webhooks::activity_dispatch::django_dumps;
    pub use opendash_jobs::tasks_webhooks::activity_dispatch::ISSUE_ACTIVITY_TASK; // also imported by the overlay as `opendash_jobs::tasks_webhooks::ISSUE_ACTIVITY_TASK`.
    pub use opendash_jobs::tasks_webhooks::webhook_fanout::MODEL_ACTIVITY_TASK_NAME;
    pub use opendash_jobs::tasks_webhooks::ARCHIVE_AND_CLOSE_TASK;
    pub use opendash_jobs::tasks_webhooks::PROCESS_LOGS_TASK;
    pub use opendash_jobs::tasks_webhooks::TRACK_EVENT_TASK;
    pub use opendash_jobs::worker::run_worker;
    pub use opendash_jobs::worker::Handler;
    pub use opendash_jobs::worker::Registry; // also imported by the overlay as `opendash_jobs::Registry`.
    pub use opendash_jobs::worker::Verdict;
    pub use opendash_jobs::OssWorkerCtx;
    pub use opendash_jobs::TaskMessage;
    pub use opendash_jobs::WorkerConfig;
    pub use opendash_types::agent_runs::AgentExecutorKind;
}

/// Database layer: pools, settings/config, transactions, and query helpers.
pub mod db {
    pub use opendash_db::agent_runs::status::AgentRunStatus;
    pub use opendash_db::app_integrations::queries_github::next_url;
    pub use opendash_db::app_integrations::queries_github::DEFAULT_TIMEOUT_SECONDS;
    pub use opendash_db::app_integrations::queries_github::GITHUB_ACCEPT_HEADER;
    pub use opendash_db::app_integrations::queries_github::GITHUB_API_BASE;
    pub use opendash_db::app_integrations::queries_github::GITHUB_API_VERSION_HEADER;
    pub use opendash_db::app_pages::strip::ml_strip_tags;
    pub use opendash_db::app_project::models::project_member;
    pub use opendash_db::config::registry::ConfigRegistry;
    pub use opendash_db::config::registry::ConfigSource;
    pub use opendash_db::config::settings::OpenDashAgentSettings;
    pub use opendash_db::config::settings::RunnerSettings;
    pub use opendash_db::config::AssistantSettings;
    pub use opendash_db::config::NoOverlay;
    pub use opendash_db::config::Profile;
    pub use opendash_db::config::Settings;
    pub use opendash_db::config::SettingsOverlay;
    pub use opendash_db::license::models::instance::TABLE;
    pub use opendash_db::license::models::instance_admin;
    pub use opendash_db::license::models::instance_configuration;
    pub use opendash_db::license::queries::admin_get_by_instance_user_sql;
    pub use opendash_db::license::queries::create_instance_admin;
    pub use opendash_db::license::queries::fetch_instance_first;
    pub use opendash_db::license::queries::map_instance_admin_row;
    pub use opendash_db::license::queries::map_instance_row;
    pub use opendash_db::license::queries::soft_delete_configs_by_keys;
    pub use opendash_db::license::queries::update_instance_setup;
    pub use opendash_db::license::queries::ADMIN_INSERT_SQL;
    pub use opendash_db::license::queries::ADMIN_PERMISSION_ROLE_GTE;
    pub use opendash_db::license::queries::INSTANCE_FIRST_SQL;
    pub use opendash_db::orchestration::querysets::fetch_is_workspace_member;
    pub use opendash_db::orchestration::runs::active_run_for;
    pub use opendash_db::orchestration::runs::latest_prior_run;
    // NEWPIDASH-37: the SeaORM-over-sqlx bridge; the overlay's
    // transaction-held calls need it after the Batch 3 ORM migration.
    pub use opendash_db::orm_tx::TxConn;
    pub use opendash_db::pool::Pools; // also imported by the overlay as `opendash_db::Pools`.
    pub use opendash_db::redis::client_from_settings; // canonical settings client (PIDASHCONV-1593).
    pub use opendash_db::redis::RedisHandle;
    pub use opendash_db::runner_enroll::columns::machine_token;
    pub use opendash_db::runner_enroll::columns::runner;
    pub use opendash_db::runner_sessions::models::runner_session;
    pub use opendash_db::runner_sessions::outbox::schedule_stream_cleanup_for_runner;
    pub use opendash_db::sea_orm_connection;
    pub use opendash_db::soft_delete::DELETED_AT;
    pub use opendash_db::tasks_cleanup::cleanup_queries::MongoSink;
    pub use opendash_db::tasks_ticker::jitter_seconds;
    pub use opendash_db::tasks_ticker::models::issue_agent_ticker::IssueAgentTicker;
    pub use opendash_db::tx::Transaction;
    pub use opendash_db::DbConfig;
}

/// Native OSS schema migrator (NEWPIDASH-380): the migration set and the
/// migrator entry points the cloud binary builds its combined migrator from
/// (OSS set plus the cloud apps' migrations, like INSTALLED_APPS). The
/// combined-migrator builder itself is owned by the private follow-up; it
/// composes these exports rather than copying them.
pub mod migration {
    pub use pidash_migration::check;
    pub use pidash_migration::run_check;
    pub use pidash_migration::run_status;
    pub use pidash_migration::run_up;
    pub use pidash_migration::same_database;
    pub use pidash_migration::select_read_url;
    pub use pidash_migration::select_up_url;
    pub use pidash_migration::status;
    pub use pidash_migration::up;
    pub use pidash_migration::MigrationError;
    pub use pidash_migration::Status;
    pub use pidash_migration::BASELINE;
    pub use pidash_migration::FORWARDS;
    pub use pidash_migration::HISTORY_TABLE;
    pub use pidash_migration::LOCK_ID;
    pub use pidash_migration::NATIVE;
}

/// OpenHub assistant-model catalog (NEWPIDASH-302): the enabled
/// `openhub` rows and the default, read from the OSS-owned
/// `rust_runner_model_catalog` table. The overlay (cloud) calls these
/// instead of copying the query.
pub mod runner_models {
    pub use opendash_api::runner_models::guards::CATALOG_AGENTS;
    pub use opendash_api::runner_models::guards::KNOWN_AGENTS;
    pub use opendash_api::runner_models::guards::OPENHUB_AGENT;
    pub use opendash_api::runner_models::openhub_default_model;
    pub use opendash_api::runner_models::openhub_enabled_rows;
    pub use opendash_db::entity::rust_runner_model_catalog;
}

/// Test-only helpers shared with the overlay. Empty: the seed
/// imports no test-only items; OVL-03 (PIDASHCONV-1541)..OVL-07
/// (PIDASHCONV-1545) add what the overlay harness needs.
pub mod testkit {}

#[cfg(test)]
mod tests {
    /// OVL-11 residue (PIDASHCONV-1626): both helpers resolve through
    /// the SDK facade.
    #[test]
    fn compat_http_helpers_are_exported() {
        assert_eq!(
            crate::compat::http::split_authority("//h/p"),
            Some(("h", "/p"))
        );
        // `form_field` resolves through the same module re-export; its
        // behaviour is pinned by pidash-compat's own tests (the facade
        // takes no external deps, so no `HeaderMap` is built here).
        let _ = std::mem::size_of_val(&crate::compat::http::form_field);
    }

    /// OVL-10 residue (PIDASHCONV-1646): the float repr resolves through
    /// the SDK facade via the existing `opendash_compat::py` module
    /// re-export. Behaviour is pinned by pidash-compat's own
    /// `py_json_float_cases` + halfway tests; this only locks the path.
    #[test]
    fn compat_py_float_is_exported() {
        assert_eq!(crate::compat::py::py_json_float(0.5), "0.5");
        assert_eq!(crate::compat::py::py_json_float(f64::INFINITY), "Infinity");
    }

    /// OVL-10 (PIDASHCONV-1656): the v1 project renderer and its
    /// input/error types resolve through the SDK facade. Behaviour is
    /// pinned by `opendash_api`'s `render_project_with_annotations` live
    /// test (the renderer needs a pool); this only locks the paths.
    #[test]
    fn read_project_renderer_is_exported() {
        let _ = std::mem::size_of_val(&crate::read::render_project);
        let ann = crate::read::ReadAnnotations {
            total_members: 7,
            total_cycles: 3,
            total_modules: 2,
            is_member: true,
            sort_order: Some(15000.0),
            member_role: Some(20),
            is_deployed: false,
        };
        assert_eq!(ann.total_members, 7);
        let error = crate::read::Denial::ServerError;
        assert_eq!(format!("{error:?}"), "ServerError");
    }

    /// OVL-10 (PIDASHCONV-1656): the state `__all__` renderer resolves
    /// through the SDK facade with the same 19-key wire bytes MCP
    /// `list_states` ports today.
    #[test]
    fn read_state_all_renderer_is_exported() {
        let map = crate::read::state_base_map(
            "11111111-1111-1111-1111-111111111111",
            "2026-01-02T03:04:05+00:00",
            "2026-01-03T04:05:06+00:00",
            Some("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa".to_owned()),
            None,
            None,
            "22222222-2222-2222-2222-222222222222",
            "33333333-3333-3333-3333-333333333333",
            "CT State",
            "desc",
            "#fff",
            "ct-state",
            15000.0,
            "backlog",
            false,
            false,
            true,
            Some("github"),
            None,
        );
        let keys: Vec<&str> = map.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            [
                "id",
                "created_at",
                "updated_at",
                "deleted_at",
                "name",
                "description",
                "color",
                "slug",
                "sequence",
                "group",
                "is_triage",
                "is_hidden",
                "default",
                "external_source",
                "external_id",
                "created_by",
                "updated_by",
                "project",
                "workspace",
            ]
        );
        assert!(map["updated_by"].is_null());
        assert_eq!(map["default"].as_bool(), Some(true));
    }

    /// OVL-10 (PIDASHCONV-1656): the v1 comment renderer and its input
    /// row type resolve through the SDK facade. Behaviour is pinned by
    /// `shape_social`'s `comment_value_unannotated` test (building a
    /// `DecodedComment` needs a `serde_json::Value`, which the dep-free
    /// facade cannot name); this only locks the paths.
    #[test]
    fn read_comment_value_is_exported() {
        let _ = std::mem::size_of_val(&crate::read::render_comment_value);
        let _ = std::mem::size_of::<crate::read::DecodedComment>();
        let _ = std::mem::size_of::<crate::read::SocialRenderError>();
    }

    /// NEWPIDASH-37: the scheduler service entries resolve through the
    /// SDK facade. Behaviour is pinned by `opendash_api`'s cores (the
    /// entries call the same functions the v1 handlers call) and by the
    /// v1_schedulers contract suite; this only locks the paths.
    #[test]
    fn operations_schedulers_is_exported() {
        use crate::operations::schedulers;
        let _ = std::mem::size_of_val(&schedulers::list_definitions);
        let _ = std::mem::size_of_val(&schedulers::list_project_schedulers);
        let _ = std::mem::size_of_val(&schedulers::get_scheduler);
        let _ = std::mem::size_of_val(&schedulers::list_runs);
        let _ = std::mem::size_of_val(&schedulers::patch_binding);
        let _ = std::mem::size_of_val(&schedulers::run_now);
        let _ = std::mem::size_of_val(&schedulers::install_binding);
        let _ = std::mem::size_of_val(&schedulers::uninstall_binding);
        let _ = std::mem::size_of_val(&schedulers::create_definition);
        let _ = std::mem::size_of_val(&schedulers::patch_definition);
        let _ = std::mem::size_of_val(&schedulers::delete_definition);
        let _ = std::mem::size_of_val(&schedulers::denial_parts);
        let _ = std::mem::size_of::<schedulers::ServiceCtx>();
        let _ = std::mem::size_of::<schedulers::ListParams>();
        let _ = std::mem::size_of::<schedulers::Outcome>();
        let _ = std::mem::size_of::<schedulers::Denial>();
        let params = schedulers::ListParams::empty();
        assert!(params.per_page.is_none());
    }
}
