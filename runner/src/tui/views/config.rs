//! Per-runner editable-field machinery used by the Runners tab.
//!
//! Splits cleanly into a *data layer* (FieldId / FieldKind / FIELDS,
//! `display_value`, `set_text_value`, `toggle_bool`, `cycle_enum`,
//! `differs`) and a small *render layer* used by the Runners tab to
//! draw the settings panel (`editable_lines`, `footer`,
//! `runner_picker_bar`).
//!
//! The data layer is purely-functional — it takes a `Config` plus a
//! runner index. The render layer takes the same data plus the
//! tab's local pane state (selected field index + optional in-flight
//! edit buffer). No `AppState`-or-`AppData`-coupled functions
//! survive: the Runners tab passes its own state explicitly.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};

use crate::config::schema::{AgentKind, Config};
use crate::service::reload::ReloadOutcome;

use super::super::app::AppData;

pub const AGENT_KINDS: &[&str] = &[
    "codex",
    "claude-code",
    "cursor-agent",
    "open-claw",
    "grok",
    "antigravity",
    "muse-code",
];
pub const LOG_LEVELS: &[&str] = &["trace", "debug", "info", "warn", "error"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldId {
    RunnerName,
    WorkspaceWorkingDir,
    AgentKind,
    CodexBinary,
    CodexModelDefault,
    ClaudeBinary,
    ClaudeModelDefault,
    CursorBinary,
    CursorModelDefault,
    OpenClawBinary,
    OpenClawModelDefault,
    GrokBinary,
    GrokModelDefault,
    AntigravityBinary,
    AntigravityModelDefault,
    MuseCodeBinary,
    MuseCodeModelDefault,
    ApprovalAutoReadonly,
    ApprovalAutoWrites,
    ApprovalAutoNetwork,
    LogLevel,
    LogRetentionDays,
}

impl FieldId {
    /// Stable `&'static str` identifier used by the focus tree.
    pub fn id_str(self) -> &'static str {
        match self {
            FieldId::RunnerName => "field:runner_name",
            FieldId::WorkspaceWorkingDir => "field:workspace_working_dir",
            FieldId::AgentKind => "field:agent_kind",
            FieldId::CodexBinary => "field:codex_binary",
            FieldId::CodexModelDefault => "field:codex_model_default",
            FieldId::ClaudeBinary => "field:claude_binary",
            FieldId::ClaudeModelDefault => "field:claude_model_default",
            FieldId::CursorBinary => "field:cursor_binary",
            FieldId::CursorModelDefault => "field:cursor_model_default",
            FieldId::OpenClawBinary => "field:openclaw_binary",
            FieldId::OpenClawModelDefault => "field:openclaw_model_default",
            FieldId::GrokBinary => "field:grok_binary",
            FieldId::GrokModelDefault => "field:grok_model_default",
            FieldId::AntigravityBinary => "field:antigravity_binary",
            FieldId::AntigravityModelDefault => "field:antigravity_model_default",
            FieldId::MuseCodeBinary => "field:muse_code_binary",
            FieldId::MuseCodeModelDefault => "field:muse_code_model_default",
            FieldId::ApprovalAutoReadonly => "field:approval_auto_readonly",
            FieldId::ApprovalAutoWrites => "field:approval_auto_writes",
            FieldId::ApprovalAutoNetwork => "field:approval_auto_network",
            FieldId::LogLevel => "field:log_level",
            FieldId::LogRetentionDays => "field:log_retention_days",
        }
    }

    pub fn from_id_str(s: &str) -> Option<Self> {
        Some(match s {
            "field:runner_name" => FieldId::RunnerName,
            "field:workspace_working_dir" => FieldId::WorkspaceWorkingDir,
            "field:agent_kind" => FieldId::AgentKind,
            "field:codex_binary" => FieldId::CodexBinary,
            "field:codex_model_default" => FieldId::CodexModelDefault,
            "field:claude_binary" => FieldId::ClaudeBinary,
            "field:claude_model_default" => FieldId::ClaudeModelDefault,
            "field:cursor_binary" => FieldId::CursorBinary,
            "field:cursor_model_default" => FieldId::CursorModelDefault,
            "field:openclaw_binary" => FieldId::OpenClawBinary,
            "field:openclaw_model_default" => FieldId::OpenClawModelDefault,
            "field:grok_binary" => FieldId::GrokBinary,
            "field:grok_model_default" => FieldId::GrokModelDefault,
            "field:antigravity_binary" => FieldId::AntigravityBinary,
            "field:antigravity_model_default" => FieldId::AntigravityModelDefault,
            "field:muse_code_binary" => FieldId::MuseCodeBinary,
            "field:muse_code_model_default" => FieldId::MuseCodeModelDefault,
            "field:approval_auto_readonly" => FieldId::ApprovalAutoReadonly,
            "field:approval_auto_writes" => FieldId::ApprovalAutoWrites,
            "field:approval_auto_network" => FieldId::ApprovalAutoNetwork,
            "field:log_level" => FieldId::LogLevel,
            "field:log_retention_days" => FieldId::LogRetentionDays,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy)]
pub enum FieldKind {
    Text,
    Bool,
    Enum(&'static [&'static str]),
    U32,
}

pub struct FieldSpec {
    pub id: FieldId,
    pub label: &'static str,
    pub section: &'static str,
    pub kind: FieldKind,
}

pub const FIELDS: &[FieldSpec] = &[
    FieldSpec {
        id: FieldId::RunnerName,
        label: "name",
        section: "Runner",
        kind: FieldKind::Text,
    },
    FieldSpec {
        id: FieldId::WorkspaceWorkingDir,
        label: "working_dir",
        section: "Workspace",
        kind: FieldKind::Text,
    },
    FieldSpec {
        id: FieldId::AgentKind,
        label: "kind",
        section: "Agent",
        kind: FieldKind::Enum(AGENT_KINDS),
    },
    FieldSpec {
        id: FieldId::CodexBinary,
        label: "binary",
        section: "Codex",
        kind: FieldKind::Text,
    },
    FieldSpec {
        id: FieldId::CodexModelDefault,
        label: "model_default",
        section: "Codex",
        kind: FieldKind::Text,
    },
    FieldSpec {
        id: FieldId::ClaudeBinary,
        label: "binary",
        section: "Claude Code",
        kind: FieldKind::Text,
    },
    FieldSpec {
        id: FieldId::ClaudeModelDefault,
        label: "model_default",
        section: "Claude Code",
        kind: FieldKind::Text,
    },
    FieldSpec {
        id: FieldId::CursorBinary,
        label: "binary",
        section: "Cursor Agent",
        kind: FieldKind::Text,
    },
    FieldSpec {
        id: FieldId::CursorModelDefault,
        label: "model_default",
        section: "Cursor Agent",
        kind: FieldKind::Text,
    },
    FieldSpec {
        id: FieldId::OpenClawBinary,
        label: "binary",
        section: "OpenClaw",
        kind: FieldKind::Text,
    },
    FieldSpec {
        id: FieldId::OpenClawModelDefault,
        label: "model_default",
        section: "OpenClaw",
        kind: FieldKind::Text,
    },
    FieldSpec {
        id: FieldId::GrokBinary,
        label: "binary",
        section: "Grok",
        kind: FieldKind::Text,
    },
    FieldSpec {
        id: FieldId::GrokModelDefault,
        label: "model_default",
        section: "Grok",
        kind: FieldKind::Text,
    },
    FieldSpec {
        id: FieldId::AntigravityBinary,
        label: "binary",
        section: "Antigravity",
        kind: FieldKind::Text,
    },
    FieldSpec {
        id: FieldId::AntigravityModelDefault,
        label: "model_default",
        section: "Antigravity",
        kind: FieldKind::Text,
    },
    FieldSpec {
        id: FieldId::MuseCodeBinary,
        label: "binary",
        section: "Muse Code",
        kind: FieldKind::Text,
    },
    FieldSpec {
        id: FieldId::MuseCodeModelDefault,
        label: "model_default",
        section: "Muse Code",
        kind: FieldKind::Text,
    },
    FieldSpec {
        id: FieldId::ApprovalAutoReadonly,
        label: "auto_approve_readonly_shell",
        section: "Approval policy",
        kind: FieldKind::Bool,
    },
    FieldSpec {
        id: FieldId::ApprovalAutoWrites,
        label: "auto_approve_workspace_writes",
        section: "Approval policy",
        kind: FieldKind::Bool,
    },
    FieldSpec {
        id: FieldId::ApprovalAutoNetwork,
        label: "auto_approve_network",
        section: "Approval policy",
        kind: FieldKind::Bool,
    },
];

pub fn field_count() -> usize {
    FIELDS.len()
}

pub fn field_at(idx: usize) -> &'static FieldSpec {
    &FIELDS[idx.min(FIELDS.len() - 1)]
}

/// The `AgentKind` an agent-specific config field belongs to, or `None`
/// for fields that aren't tied to a particular agent (those are always
/// shown regardless of the runner's selected kind).
pub fn field_agent_kind(id: FieldId) -> Option<AgentKind> {
    match id {
        FieldId::CodexBinary | FieldId::CodexModelDefault => Some(AgentKind::Codex),
        FieldId::ClaudeBinary | FieldId::ClaudeModelDefault => Some(AgentKind::ClaudeCode),
        FieldId::CursorBinary | FieldId::CursorModelDefault => Some(AgentKind::CursorAgent),
        FieldId::OpenClawBinary | FieldId::OpenClawModelDefault => Some(AgentKind::OpenClaw),
        FieldId::GrokBinary | FieldId::GrokModelDefault => Some(AgentKind::Grok),
        FieldId::AntigravityBinary | FieldId::AntigravityModelDefault => {
            Some(AgentKind::Antigravity)
        }
        FieldId::MuseCodeBinary | FieldId::MuseCodeModelDefault => Some(AgentKind::MuseCode),
        _ => None,
    }
}

/// The agent kind selected by the runner at `runner_idx`, defaulting to
/// `AgentKind::default()` when no runner exists so the panel still renders a
/// coherent section.
fn selected_agent_kind(cfg: &Config, runner_idx: usize) -> AgentKind {
    runner_at(cfg, runner_idx)
        .map(|r| r.agent.kind)
        .unwrap_or_default()
}

/// Whether a field should be shown (and navigable) for the runner at
/// `runner_idx`. Agent-specific `binary` / `model_default` fields are visible
/// only when they belong to that runner's selected `agent.kind`; every other
/// field is always visible. The Runners-tab render layer and the focus tree
/// share this predicate so keyboard navigation never lands on a field that
/// isn't drawn.
pub fn field_visible(cfg: &Config, id: FieldId, runner_idx: usize) -> bool {
    match field_agent_kind(id) {
        None => true,
        Some(kind) => selected_agent_kind(cfg, runner_idx) == kind,
    }
}

fn runner_at(cfg: &Config, idx: usize) -> Option<&crate::config::schema::RunnerConfig> {
    if cfg.runners.is_empty() {
        return None;
    }
    let i = idx.min(cfg.runners.len() - 1);
    cfg.runners.get(i)
}

fn runner_at_mut(cfg: &mut Config, idx: usize) -> Option<&mut crate::config::schema::RunnerConfig> {
    if cfg.runners.is_empty() {
        return None;
    }
    let i = idx.min(cfg.runners.len() - 1);
    cfg.runners.get_mut(i)
}

pub fn display_value(cfg: &Config, id: FieldId, runner_idx: usize) -> String {
    if let FieldId::LogLevel = id {
        return cfg.daemon.log_level.clone();
    }
    if let FieldId::LogRetentionDays = id {
        return cfg.daemon.log_retention_days.to_string();
    }
    let Some(runner) = runner_at(cfg, runner_idx) else {
        return String::new();
    };
    match id {
        FieldId::RunnerName => runner.name.clone(),
        FieldId::WorkspaceWorkingDir => runner.workspace.working_dir.display().to_string(),
        FieldId::AgentKind => match runner.agent.kind {
            AgentKind::Codex => "codex".into(),
            AgentKind::ClaudeCode => "claude-code".into(),
            AgentKind::CursorAgent => "cursor-agent".into(),
            AgentKind::OpenClaw => "open-claw".into(),
            AgentKind::Grok => "grok".into(),
            AgentKind::Antigravity => "antigravity".into(),
            AgentKind::MuseCode => "muse-code".into(),
            AgentKind::OpenDashAgent => "engine".into(),
        },
        FieldId::CodexBinary => runner.codex.binary.clone(),
        FieldId::CodexModelDefault => runner.codex.model_default.clone().unwrap_or_default(),
        FieldId::ClaudeBinary => runner.claude_code.binary.clone(),
        FieldId::ClaudeModelDefault => runner.claude_code.model_default.clone().unwrap_or_default(),
        FieldId::CursorBinary => runner.cursor_agent.binary.clone(),
        FieldId::CursorModelDefault => runner
            .cursor_agent
            .model_default
            .clone()
            .unwrap_or_default(),
        FieldId::OpenClawBinary => runner.openclaw.binary.clone(),
        FieldId::OpenClawModelDefault => runner.openclaw.model_default.clone().unwrap_or_default(),
        FieldId::GrokBinary => runner.grok.binary.clone(),
        FieldId::GrokModelDefault => runner.grok.model_default.clone().unwrap_or_default(),
        FieldId::AntigravityBinary => runner.antigravity.binary.clone(),
        FieldId::AntigravityModelDefault => {
            runner.antigravity.model_default.clone().unwrap_or_default()
        }
        FieldId::MuseCodeBinary => runner.muse_code.binary.clone(),
        FieldId::MuseCodeModelDefault => runner.muse_code.model_default.clone().unwrap_or_default(),
        FieldId::ApprovalAutoReadonly => runner
            .approval_policy
            .auto_approve_readonly_shell
            .to_string(),
        FieldId::ApprovalAutoWrites => runner
            .approval_policy
            .auto_approve_workspace_writes
            .to_string(),
        FieldId::ApprovalAutoNetwork => runner.approval_policy.auto_approve_network.to_string(),
        FieldId::LogLevel | FieldId::LogRetentionDays => unreachable!(),
    }
}

pub fn set_text_value(
    cfg: &mut Config,
    id: FieldId,
    s: &str,
    runner_idx: usize,
) -> Result<(), String> {
    if matches!(id, FieldId::LogRetentionDays) {
        let n: u32 = s
            .parse()
            .map_err(|_| format!("expected a non-negative integer, got {s:?}"))?;
        cfg.daemon.log_retention_days = n;
        return Ok(());
    }
    let Some(runner) = runner_at_mut(cfg, runner_idx) else {
        return Err("no runners configured; add one with `pidash runner add` first".into());
    };
    match id {
        FieldId::RunnerName => {
            crate::util::runner_name::validate(s).map_err(|e| e.to_string())?;
            runner.name = s.to_string();
        }
        FieldId::WorkspaceWorkingDir => {
            if s.trim().is_empty() {
                return Err("working_dir cannot be empty".into());
            }
            runner.workspace.working_dir = std::path::PathBuf::from(s);
        }
        FieldId::CodexBinary => {
            if s.trim().is_empty() {
                return Err("binary cannot be empty".into());
            }
            runner.codex.binary = s.to_string();
        }
        FieldId::CodexModelDefault => {
            runner.codex.model_default = if s.is_empty() {
                None
            } else {
                Some(s.to_string())
            };
            // An effort only applies alongside an explicit model.
            if runner.codex.model_default.is_none() {
                runner.codex.effort_default = None;
            }
        }
        FieldId::ClaudeBinary => {
            if s.trim().is_empty() {
                return Err("binary cannot be empty".into());
            }
            runner.claude_code.binary = s.to_string();
        }
        FieldId::ClaudeModelDefault => {
            runner.claude_code.model_default = if s.is_empty() {
                None
            } else {
                Some(s.to_string())
            };
            if runner.claude_code.model_default.is_none() {
                runner.claude_code.effort_default = None;
            }
        }
        FieldId::CursorBinary => {
            if s.trim().is_empty() {
                return Err("binary cannot be empty".into());
            }
            runner.cursor_agent.binary = s.to_string();
        }
        FieldId::CursorModelDefault => {
            runner.cursor_agent.model_default = if s.is_empty() {
                None
            } else {
                Some(s.to_string())
            };
        }
        FieldId::OpenClawBinary => {
            if s.trim().is_empty() {
                return Err("binary cannot be empty".into());
            }
            runner.openclaw.binary = s.to_string();
        }
        FieldId::OpenClawModelDefault => {
            runner.openclaw.model_default = if s.is_empty() {
                None
            } else {
                Some(s.to_string())
            };
        }
        FieldId::GrokBinary => {
            if s.trim().is_empty() {
                return Err("binary cannot be empty".into());
            }
            runner.grok.binary = s.to_string();
        }
        FieldId::GrokModelDefault => {
            runner.grok.model_default = if s.is_empty() {
                None
            } else {
                Some(s.to_string())
            };
        }
        FieldId::AntigravityBinary => {
            if s.trim().is_empty() {
                return Err("binary cannot be empty".into());
            }
            runner.antigravity.binary = s.to_string();
        }
        FieldId::AntigravityModelDefault => {
            runner.antigravity.model_default = if s.is_empty() {
                None
            } else {
                Some(s.to_string())
            };
        }
        FieldId::MuseCodeBinary => {
            if s.trim().is_empty() {
                return Err("binary cannot be empty".into());
            }
            runner.muse_code.binary = s.to_string();
        }
        FieldId::MuseCodeModelDefault => {
            runner.muse_code.model_default = if s.is_empty() {
                None
            } else {
                Some(s.to_string())
            };
            if runner.muse_code.model_default.is_none() {
                runner.muse_code.effort_default = None;
            }
        }
        FieldId::AgentKind
        | FieldId::ApprovalAutoReadonly
        | FieldId::ApprovalAutoWrites
        | FieldId::ApprovalAutoNetwork
        | FieldId::LogLevel
        | FieldId::LogRetentionDays => {
            return Err("field is not a text input; use Enter to toggle/cycle instead".into());
        }
    }
    Ok(())
}

pub fn toggle_bool(cfg: &mut Config, id: FieldId, runner_idx: usize) {
    let Some(runner) = runner_at_mut(cfg, runner_idx) else {
        return;
    };
    match id {
        FieldId::ApprovalAutoReadonly => {
            let v = &mut runner.approval_policy.auto_approve_readonly_shell;
            *v = !*v;
        }
        FieldId::ApprovalAutoWrites => {
            let v = &mut runner.approval_policy.auto_approve_workspace_writes;
            *v = !*v;
        }
        FieldId::ApprovalAutoNetwork => {
            let v = &mut runner.approval_policy.auto_approve_network;
            *v = !*v;
        }
        _ => {}
    }
}

pub fn cycle_enum(cfg: &mut Config, id: FieldId, runner_idx: usize) {
    match id {
        FieldId::AgentKind => {
            let Some(runner) = runner_at_mut(cfg, runner_idx) else {
                return;
            };
            runner.agent.kind = match runner.agent.kind {
                AgentKind::Codex => AgentKind::ClaudeCode,
                AgentKind::ClaudeCode => AgentKind::CursorAgent,
                AgentKind::CursorAgent => AgentKind::OpenClaw,
                AgentKind::OpenClaw => AgentKind::Grok,
                AgentKind::Grok => AgentKind::Antigravity,
                AgentKind::Antigravity => AgentKind::MuseCode,
                AgentKind::MuseCode => AgentKind::Codex,
                // An engine runner is enrolled as one (`pidash runner add
                // --agent engine`); its agent is not switchable here.
                AgentKind::OpenDashAgent => AgentKind::OpenDashAgent,
            };
        }
        FieldId::LogLevel => {
            let cur = LOG_LEVELS
                .iter()
                .position(|s| *s == cfg.daemon.log_level)
                .unwrap_or(2);
            cfg.daemon.log_level = LOG_LEVELS[(cur + 1) % LOG_LEVELS.len()].to_string();
        }
        _ => {}
    }
}

pub fn differs(a: &Config, b: &Config) -> bool {
    if a.daemon.log_level != b.daemon.log_level
        || a.daemon.log_retention_days != b.daemon.log_retention_days
    {
        return true;
    }
    let n = a.runners.len().max(b.runners.len()).max(1);
    for idx in 0..n {
        for f in FIELDS {
            if display_value(a, f.id, idx) != display_value(b, f.id, idx) {
                return true;
            }
        }
    }
    false
}

// --- rendering helpers — all parameter-driven, no `AppState` access ----------

pub fn runner_picker_bar(data: &AppData) -> Paragraph<'static> {
    let Some(working) = data.config_working.as_ref() else {
        return Paragraph::new(Line::raw(""))
            .block(Block::default().borders(Borders::ALL).title(" Runners "));
    };
    let total = working.runners.len();
    let picked = data
        .picker_runner_index()
        .unwrap_or(0)
        .min(total.saturating_sub(1));
    let mut spans: Vec<Span<'static>> = Vec::new();
    for (i, r) in working.runners.iter().enumerate() {
        let label = format!(" {}. {} ", i + 1, r.name);
        let style = if i == picked {
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::Gray)
        };
        spans.push(Span::styled(label, style));
        spans.push(Span::raw("  "));
    }
    spans.push(Span::styled(
        "   [<] prev  [>] next  [Alt+1..9] jump".to_string(),
        Style::default().add_modifier(Modifier::DIM),
    ));
    Paragraph::new(Line::from(spans)).block(Block::default().borders(Borders::ALL).title(format!(
        " Runners ({}/{}) ",
        picked + 1,
        total
    )))
}

pub fn editable_lines(
    working: &Config,
    loaded: &Option<Config>,
    selected_field_idx: usize,
    runner_idx: usize,
    edit_buffer: Option<&str>,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let selected_idx = selected_field_idx.min(field_count().saturating_sub(1));

    lines.push(section_header("Runner"));
    lines.extend(render_editable_row(
        working,
        loaded,
        selected_idx,
        index_of(FieldId::RunnerName),
        runner_idx,
        edit_buffer,
    ));
    if let Some(picked_runner) = runner_at(working, runner_idx) {
        lines.push(readonly_row(
            "workspace_slug",
            picked_runner.workspace_slug.as_deref().unwrap_or("-"),
        ));
        if let Some(slug) = picked_runner.project_slug.as_deref() {
            lines.push(readonly_row("project_slug", slug));
        }
    } else {
        lines.push(readonly_hint(
            "(no runners configured — add one from the Runners tab)",
        ));
    }
    lines.push(readonly_hint(
        "workspace + project are bound at registration. Re-register or use \
         `pidash token add-runner` to change them.",
    ));
    lines.push(Line::raw(""));

    lines.push(section_header("Workspace"));
    lines.extend(render_editable_row(
        working,
        loaded,
        selected_idx,
        index_of(FieldId::WorkspaceWorkingDir),
        runner_idx,
        edit_buffer,
    ));
    lines.push(Line::raw(""));

    lines.push(section_header("Agent"));
    lines.extend(render_editable_row(
        working,
        loaded,
        selected_idx,
        index_of(FieldId::AgentKind),
        runner_idx,
        edit_buffer,
    ));
    lines.push(Line::raw(""));

    // Per-agent binary / model_default. Only the section for the runner's
    // selected `agent.kind` is drawn; the other agents' fields are hidden here
    // AND excluded from the focus tree (see `focus_tree` and `field_visible`),
    // so navigation never lands on an invisible, un-highlighted field. Rendered
    // in `FIELDS` order so the index-based selection highlight lines up.
    let selected_kind = selected_agent_kind(working, runner_idx);
    for (section, kind, ids) in [
        (
            "Codex",
            AgentKind::Codex,
            [FieldId::CodexBinary, FieldId::CodexModelDefault],
        ),
        (
            "Claude Code",
            AgentKind::ClaudeCode,
            [FieldId::ClaudeBinary, FieldId::ClaudeModelDefault],
        ),
        (
            "Cursor Agent",
            AgentKind::CursorAgent,
            [FieldId::CursorBinary, FieldId::CursorModelDefault],
        ),
        (
            "OpenClaw",
            AgentKind::OpenClaw,
            [FieldId::OpenClawBinary, FieldId::OpenClawModelDefault],
        ),
        (
            "Grok",
            AgentKind::Grok,
            [FieldId::GrokBinary, FieldId::GrokModelDefault],
        ),
        (
            "Antigravity",
            AgentKind::Antigravity,
            [FieldId::AntigravityBinary, FieldId::AntigravityModelDefault],
        ),
    ] {
        if kind != selected_kind {
            continue;
        }
        lines.push(section_header(section));
        for id in ids {
            lines.extend(render_editable_row(
                working,
                loaded,
                selected_idx,
                index_of(id),
                runner_idx,
                edit_buffer,
            ));
        }
        lines.push(Line::raw(""));
    }

    lines.push(section_header("Approval policy"));
    for id in [
        FieldId::ApprovalAutoReadonly,
        FieldId::ApprovalAutoWrites,
        FieldId::ApprovalAutoNetwork,
    ] {
        lines.extend(render_editable_row(
            working,
            loaded,
            selected_idx,
            index_of(id),
            runner_idx,
            edit_buffer,
        ));
    }
    if let Some(picked_runner) = runner_at(working, runner_idx) {
        lines.push(readonly_row(
            "allowlist_commands",
            &format!(
                "{} entries (edit via CLI / hand-edit)",
                picked_runner.approval_policy.allowlist_commands.len()
            ),
        ));
        lines.push(readonly_row(
            "denylist_commands",
            &format!(
                "{} entries (edit via CLI / hand-edit)",
                picked_runner.approval_policy.denylist_commands.len()
            ),
        ));
    }
    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled(
        "Daemon-level fields (log level, log retention) live in the General tab.",
        Style::default().add_modifier(Modifier::DIM),
    )));

    lines
}

#[allow(clippy::too_many_arguments)]
fn render_editable_row(
    working: &Config,
    loaded: &Option<Config>,
    selected_idx: usize,
    field_idx: usize,
    runner_idx: usize,
    edit_buffer: Option<&str>,
) -> Vec<Line<'static>> {
    let spec = &FIELDS[field_idx];
    let is_selected = selected_idx == field_idx;
    let editing_here = is_selected && edit_buffer.is_some();
    let displayed = if editing_here {
        format!("{}▊", edit_buffer.unwrap_or(""))
    } else {
        display_value(working, spec.id, runner_idx)
    };

    let modified = loaded
        .as_ref()
        .map(|l| {
            display_value(l, spec.id, runner_idx) != display_value(working, spec.id, runner_idx)
        })
        .unwrap_or(true);

    let marker = if is_selected { "▶" } else { " " };
    let mod_marker = if modified { "●" } else { " " };

    let value_style = if editing_here {
        Style::default().fg(Color::Yellow)
    } else if is_selected {
        Style::default()
            .fg(Color::White)
            .add_modifier(Modifier::BOLD)
    } else {
        match spec.kind {
            FieldKind::Bool => match displayed.as_str() {
                "true" => Style::default().fg(Color::Green),
                _ => Style::default().fg(Color::DarkGray),
            },
            _ => Style::default().fg(Color::White),
        }
    };

    let kind_hint = match spec.kind {
        FieldKind::Bool => "[bool — Enter to toggle]",
        FieldKind::Enum(_) => "[enum — Enter to cycle]",
        FieldKind::Text => "[text — Enter to edit]",
        FieldKind::U32 => "[number — Enter to edit]",
    };

    let row = Line::from(vec![
        Span::styled(
            format!(" {marker} "),
            Style::default()
                .fg(if is_selected {
                    Color::Cyan
                } else {
                    Color::DarkGray
                })
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("{mod_marker} "),
            Style::default().fg(if modified {
                Color::Yellow
            } else {
                Color::DarkGray
            }),
        ),
        Span::raw(format!("{:<30} ", spec.label)),
        Span::styled(displayed, value_style),
        if is_selected && !editing_here {
            Span::styled(
                format!("   {kind_hint}"),
                Style::default().add_modifier(Modifier::DIM),
            )
        } else {
            Span::raw("")
        },
    ]);
    vec![row]
}

fn readonly_row(label: &str, value: &str) -> Line<'static> {
    Line::from(vec![
        Span::styled("   ".to_string(), Style::default().fg(Color::DarkGray)),
        Span::raw(format!("{label:<30} ")),
        Span::styled(value.to_string(), Style::default().fg(Color::DarkGray)),
        Span::styled(
            "   [read-only]".to_string(),
            Style::default().add_modifier(Modifier::DIM),
        ),
    ])
}

fn readonly_hint(msg: &str) -> Line<'static> {
    Line::from(vec![
        Span::raw(" ".repeat(3 + 30 + 1)),
        Span::styled(
            format!("↳ {msg}"),
            Style::default()
                .fg(Color::DarkGray)
                .add_modifier(Modifier::DIM),
        ),
    ])
}

fn section_header(name: &str) -> Line<'static> {
    Line::from(Span::styled(
        name.to_string(),
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    ))
}

pub fn footer(
    edit_in_progress: bool,
    edit_error: Option<&str>,
    reload_outcome: Option<&ReloadOutcome>,
) -> Paragraph<'static> {
    let mut lines = Vec::new();
    let hint_line = if edit_in_progress {
        Line::from(Span::styled(
            "EDIT: [Enter] commit   [Esc] cancel   [Backspace] delete",
            Style::default().fg(Color::Yellow),
        ))
    } else {
        Line::from(Span::styled(
            "[j/k ↑/↓] move   [Enter] edit   [w] save+reload   [Esc] discard edits",
            Style::default().add_modifier(Modifier::DIM),
        ))
    };
    lines.push(hint_line);

    if let Some(e) = edit_error {
        lines.push(Line::from(Span::styled(
            e.to_string(),
            Style::default().fg(Color::Red),
        )));
    }

    if let Some(out) = reload_outcome {
        if out.ok {
            lines.push(Line::from(Span::styled(
                format!("✓ {}", out.summary),
                Style::default().fg(Color::Green),
            )));
        } else {
            lines.push(Line::from(Span::styled(
                format!("✗ {}", out.summary),
                Style::default().fg(Color::Red),
            )));
            if let Some(detail) = &out.detail {
                let first = detail.lines().next().unwrap_or("").to_string();
                lines.push(Line::from(Span::styled(
                    first,
                    Style::default().fg(Color::Red),
                )));
            }
        }
    }

    Paragraph::new(lines)
        .block(Block::default().borders(Borders::ALL).title(" Status "))
        .wrap(Wrap { trim: true })
}

fn index_of(id: FieldId) -> usize {
    FIELDS
        .iter()
        .position(|f| f.id == id)
        .expect("FieldId missing from FIELDS table")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::schema::{Config, DaemonConfig, RunnerConfig, WorkspaceSection};
    use std::path::PathBuf;
    use uuid::Uuid;

    fn config_with_kind(kind: AgentKind) -> Config {
        let mut runner = RunnerConfig {
            name: "r".into(),
            runner_id: Uuid::new_v4(),
            workspace_slug: Some("acme".into()),
            project_slug: Some("TEST".into()),
            pod_id: None,
            workspace: WorkspaceSection {
                working_dir: PathBuf::from("/tmp/pidash-test"),
            },
            agent: Default::default(),
            codex: Default::default(),
            claude_code: Default::default(),
            cursor_agent: Default::default(),
            openclaw: Default::default(),
            grok: Default::default(),
            antigravity: Default::default(),
            muse_code: Default::default(),
            approval_policy: Default::default(),
            pull_requests: Default::default(),
        };
        runner.agent.kind = kind;
        Config {
            engine: Default::default(),
            auth: Default::default(),
            auth_event: None,
            version: 2,
            daemon: DaemonConfig {
                allow_transcript_requests: true,
                cloud_url: "https://pidash.example".into(),
                dev_machine_id: None,
                log_level: "info".into(),
                log_retention_days: 14,
                agent_observability_v1: false,
                agent_watchdog: Default::default(),
                auto_update: true,
                max_concurrent_agent_runs: 3,
            },
            runners: vec![runner],
            cli: None,
        }
    }

    #[test]
    fn clearing_a_model_clears_its_effort() {
        for kind in [AgentKind::Codex, AgentKind::ClaudeCode, AgentKind::MuseCode] {
            let mut cfg = config_with_kind(kind);
            let field = match kind {
                AgentKind::Codex => FieldId::CodexModelDefault,
                AgentKind::ClaudeCode => FieldId::ClaudeModelDefault,
                _ => FieldId::MuseCodeModelDefault,
            };
            set_text_value(&mut cfg, field, "some-model", 0).unwrap();
            *cfg.runners[0].effort_slot_mut(kind).unwrap() = Some("high".into());

            // Changing to another model keeps the effort...
            set_text_value(&mut cfg, field, "other-model", 0).unwrap();
            assert_eq!(cfg.runners[0].configured_reasoning_effort(), Some("high"));
            // ...clearing the model drops it.
            set_text_value(&mut cfg, field, "", 0).unwrap();
            assert_eq!(
                cfg.runners[0].configured_reasoning_effort(),
                None,
                "{kind:?}"
            );
        }
    }

    fn rendered_text(cfg: &Config) -> String {
        editable_lines(cfg, &None, 0, 0, None)
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|s| -> &str { s.content.as_ref() })
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn editable_lines_shows_only_selected_agent_section() {
        // Claude Code runner: the Claude section header shows; the other three
        // agent section headers are absent.
        let text = rendered_text(&config_with_kind(AgentKind::ClaudeCode));
        assert!(text.contains("Claude Code"));
        assert!(!text.contains("Codex"));
        assert!(!text.contains("Cursor Agent"));
        assert!(!text.contains("OpenClaw"));

        // Codex runner: mirror the check the other way.
        let text = rendered_text(&config_with_kind(AgentKind::Codex));
        assert!(text.contains("Codex"));
        assert!(!text.contains("Claude Code"));
        assert!(!text.contains("Cursor Agent"));
        assert!(!text.contains("OpenClaw"));
    }

    #[test]
    fn field_visible_matches_selected_kind() {
        let cfg = config_with_kind(AgentKind::CursorAgent);
        // Cursor fields visible; other agents' fields hidden.
        assert!(field_visible(&cfg, FieldId::CursorBinary, 0));
        assert!(field_visible(&cfg, FieldId::CursorModelDefault, 0));
        assert!(!field_visible(&cfg, FieldId::CodexBinary, 0));
        assert!(!field_visible(&cfg, FieldId::ClaudeBinary, 0));
        assert!(!field_visible(&cfg, FieldId::OpenClawBinary, 0));
        // Non-agent fields always visible.
        assert!(field_visible(&cfg, FieldId::AgentKind, 0));
        assert!(field_visible(&cfg, FieldId::RunnerName, 0));
        assert!(field_visible(&cfg, FieldId::ApprovalAutoReadonly, 0));
    }
}
