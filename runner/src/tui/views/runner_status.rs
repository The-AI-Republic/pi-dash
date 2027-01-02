//! Runners tab — list of every runner this daemon hosts plus the
//! per-runner settings panel for the highlighted runner.
//!
//! Four top-level focus cards on row 0:
//!
//!   `runner_list` (interactive) | `settings` (interactive, children = each
//!   editable field) | `live_state` (read-only) | `hotkeys` (read-only)
//!
//! At Layer 1 ←/→ cycles through the cards. ↑/↓ on `runner_list` moves
//! its internal cursor (and broadcasts `SelectRunner`); ↑/↓ on the other
//! cards is a no-op. Enter on `settings` dives to Layer 2 where each
//! field is an Item; Enter on a Bool/Enum field cycles in place; Enter
//! on a Text/U32 field opens an inline edit buffer (TextInput context).

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, List, ListItem, ListState, Paragraph, StatefulWidget, Widget, Wrap,
};

use super::super::app::AppData;
use super::super::event::AppEvent;
use super::super::input::keymap::Context;
use super::super::view::KeyHandled;
use super::super::view::focus::{
    FocusNode, FocusPath, border_style, dived_marker, is_focused, is_in_path,
};
use super::super::view::tab::{Tab, TabCtx, TabKind};
use super::super::widgets::{SelectableList, TextArea};
use super::config as fields;

const CARD_RUNNER_LIST: &str = "runner_list";
const CARD_SETTINGS: &str = "settings";
const CARD_LIVE_STATE: &str = "live_state";
const CARD_HOTKEYS: &str = "hotkeys";

pub struct RunnerStatusTab {
    list: SelectableList<String>,
    /// Inline edit buffer for Text/U32 fields (Layer 2 → text-input
    /// sub-state). Presence of this buffer flips the active context to
    /// `TextInput` so the dispatcher routes typing to us.
    edit_buffer: Option<TextArea>,
    /// Which field id we're editing — needed to commit back via
    /// `set_text_value` even after the cursor moves.
    editing_field: Option<fields::FieldId>,
}

impl RunnerStatusTab {
    pub fn new() -> Self {
        Self {
            list: SelectableList::new(),
            edit_buffer: None,
            editing_field: None,
        }
    }

    pub fn reconcile(&mut self, data: &AppData) {
        let ids: Vec<String> = match &data.status {
            Some(s) => s.runners.iter().map(|r| r.name.clone()).collect(),
            None => Vec::new(),
        };
        if let Some(name) = data.picker_runner_name()
            && let Some(idx) = ids.iter().position(|id| id == &name)
        {
            self.list.jump_to(idx, &ids);
            return;
        }
        self.list.reconcile(&ids);
    }

    pub fn selected_runner_name(&self, data: &AppData) -> Option<String> {
        data.picker_runner_name()
            .or_else(|| self.list.selected_id().cloned())
    }

    /// Index of the field currently selected at Layer 2 (for the
    /// settings card). Falls back to 0 when the focus path doesn't
    /// resolve (e.g. between renders).
    fn focused_field_idx(&self, focus: &FocusPath) -> usize {
        focus
            .segments()
            .last()
            .and_then(|leaf| {
                fields::FIELDS
                    .iter()
                    .position(|spec| spec.id.id_str() == *leaf)
            })
            .unwrap_or(0)
    }
}

impl Default for RunnerStatusTab {
    fn default() -> Self {
        Self::new()
    }
}

impl Tab for RunnerStatusTab {
    fn kind(&self) -> TabKind {
        TabKind::RunnerStatus
    }

    fn focus_tree(&self, data: &AppData) -> Vec<FocusNode> {
        let runners_present = data
            .config_working
            .as_ref()
            .map(|c| !c.runners.is_empty())
            .unwrap_or(false);
        let settings_children = if runners_present {
            // Only fields visible for the picked runner are navigable. Agent
            // `binary` / `model_default` fields for kinds other than the
            // runner's `agent.kind` are excluded here so up/down skips them,
            // exactly matching what `editable_lines` draws. `row` keeps the
            // original `FIELDS` index; `next_sibling` sorts+dedups rows, so the
            // gaps left by hidden fields navigate correctly.
            let runner_idx = data.picker_runner_index().unwrap_or(0);
            fields::FIELDS
                .iter()
                .enumerate()
                .filter(|(_, spec)| {
                    data.config_working
                        .as_ref()
                        .map(|cfg| fields::field_visible(cfg, spec.id, runner_idx))
                        .unwrap_or(true)
                })
                .map(|(i, spec)| FocusNode::Item {
                    id: spec.id.id_str(),
                    interactive: true,
                    row: i,
                })
                .collect()
        } else {
            Vec::new()
        };
        vec![
            FocusNode::Card {
                id: CARD_RUNNER_LIST,
                interactive: true,
                row: 0,
                children: Vec::new(),
            },
            FocusNode::Card {
                id: CARD_SETTINGS,
                interactive: runners_present,
                row: 0,
                children: settings_children,
            },
            FocusNode::Card {
                id: CARD_LIVE_STATE,
                interactive: false,
                row: 0,
                children: Vec::new(),
            },
            FocusNode::Card {
                id: CARD_HOTKEYS,
                interactive: false,
                row: 0,
                children: Vec::new(),
            },
        ]
    }

    fn render(&self, area: Rect, buf: &mut Buffer, data: &AppData, focus: &FocusPath) {
        if data.config_working.is_none() {
            render_unregistered_placeholder(area, buf);
            return;
        }
        let outer = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(8), Constraint::Length(3)])
            .split(area);
        let body = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(36), Constraint::Min(40)])
            .split(outer[0]);
        let right = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(8), Constraint::Length(11)])
            .split(body[1]);
        self.render_runner_list(body[0], buf, data, focus);
        self.render_settings_panel(right[0], buf, data, focus);
        render_live_state_panel(
            right[1],
            buf,
            data,
            self.selected_runner_name(data).as_deref(),
            is_focused(focus, CARD_LIVE_STATE),
        );
        hotkeys_card(is_focused(focus, CARD_HOTKEYS)).render(outer[1], buf);
    }

    fn handle_item_key(
        &mut self,
        key: KeyEvent,
        ctx: &mut TabCtx<'_>,
        focus: &FocusPath,
    ) -> KeyHandled {
        if key.kind != KeyEventKind::Press && key.kind != KeyEventKind::Repeat {
            return KeyHandled::NotConsumed;
        }

        // Edit-buffer path: typing Text/U32 fields. The dispatcher only
        // routes here when active_contexts() is `[TextInput]`, so all
        // other key handlers are inert in this mode.
        if self.edit_buffer.is_some() {
            if let Some(buf) = self.edit_buffer.as_mut() {
                let h = buf.handle_key(key);
                if matches!(h, KeyHandled::Consumed) {
                    return KeyHandled::Consumed;
                }
            }
            return match key.code {
                KeyCode::Enter => {
                    self.commit_edit_buffer(ctx);
                    KeyHandled::Consumed
                }
                KeyCode::Esc => {
                    self.edit_buffer = None;
                    self.editing_field = None;
                    ctx.data.config_edit_error = None;
                    KeyHandled::Consumed
                }
                _ => KeyHandled::Consumed,
            };
        }

        // List-cursor moves on the runner_list card (no sibling row
        // exists, so the dispatcher hands ↑/↓/j/k here).
        if focus.current() == Some(CARD_RUNNER_LIST) {
            let runner_ids: Vec<String> = match &ctx.data.status {
                Some(s) => s.runners.iter().map(|r| r.name.clone()).collect(),
                None => Vec::new(),
            };
            match key.code {
                KeyCode::Char('j') | KeyCode::Down => {
                    self.list.move_down(&runner_ids);
                    if let Some(name) = self.list.selected_id() {
                        ctx.tx.send(AppEvent::SelectRunnerByName(name.clone()));
                    }
                    return KeyHandled::Consumed;
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    self.list.move_up(&runner_ids);
                    if let Some(name) = self.list.selected_id() {
                        ctx.tx.send(AppEvent::SelectRunnerByName(name.clone()));
                    }
                    return KeyHandled::Consumed;
                }
                _ => {}
            }
        }

        // Tab-wide hotkeys (work regardless of which card is focused).
        match (key.code, key.modifiers) {
            (KeyCode::Char('a'), m) if !m.contains(KeyModifiers::CONTROL) => {
                let v = super::modals::add_runner::AddRunnerView::open(ctx.data);
                ctx.tx.push_view(Box::new(v));
                KeyHandled::Consumed
            }
            (KeyCode::Char('d'), m) if !m.contains(KeyModifiers::CONTROL) => {
                if let Some(name) = self.selected_runner_name(ctx.data) {
                    let v = super::modals::remove_runner::RemoveRunnerView::new(name);
                    ctx.tx.push_view(Box::new(v));
                }
                KeyHandled::Consumed
            }
            (KeyCode::Char('w'), _) => {
                ctx.tx.send(AppEvent::SaveConfig);
                KeyHandled::Consumed
            }
            _ => KeyHandled::NotConsumed,
        }
    }

    fn handle_paste(
        &mut self,
        text: String,
        _ctx: &mut TabCtx<'_>,
        _focus: &FocusPath,
    ) -> KeyHandled {
        // Only the settings edit buffer accepts text on this tab; route
        // the paste there so tokens/paths can be pasted rather than typed.
        if let Some(buf) = self.edit_buffer.as_mut() {
            buf.insert_str(&text);
            return KeyHandled::Consumed;
        }
        KeyHandled::NotConsumed
    }

    fn activate_item(
        &mut self,
        item_id: super::super::view::CardId,
        ctx: &mut TabCtx<'_>,
    ) -> KeyHandled {
        // Only settings fields are activatable items in this tab.
        let Some(field_id) = fields::FieldId::from_id_str(item_id) else {
            return KeyHandled::NotConsumed;
        };
        let Some(runner_idx) = ctx.data.picker_runner_index() else {
            return KeyHandled::NotConsumed;
        };
        let Some(cfg) = ctx.data.config_working.as_mut() else {
            return KeyHandled::NotConsumed;
        };
        ctx.data.config_edit_error = None;
        let spec = fields::FIELDS
            .iter()
            .find(|s| s.id == field_id)
            .expect("field id round-trips");
        match spec.kind {
            fields::FieldKind::Bool => fields::toggle_bool(cfg, field_id, runner_idx),
            fields::FieldKind::Enum(_) => fields::cycle_enum(cfg, field_id, runner_idx),
            fields::FieldKind::Text | fields::FieldKind::U32 => {
                let value = fields::display_value(cfg, field_id, runner_idx);
                self.edit_buffer = Some(TextArea::with_text(value));
                self.editing_field = Some(field_id);
            }
        }
        KeyHandled::Consumed
    }

    fn active_contexts(&self, focus: &FocusPath) -> Vec<Context> {
        if self.edit_buffer.is_some() {
            return vec![Context::TextInput];
        }
        // Keep the RunnerPicker (`<` / `>` / Alt+1..9) keys live anywhere
        // on this tab so the user can switch runners without going
        // back to Layer 0.
        let _ = focus;
        vec![Context::List]
    }

    fn on_focus(&mut self, ctx: &mut TabCtx<'_>) {
        self.reconcile(ctx.data);
    }
}

impl RunnerStatusTab {
    fn commit_edit_buffer(&mut self, ctx: &mut TabCtx<'_>) {
        let Some(buf) = self.edit_buffer.take() else {
            return;
        };
        let Some(id) = self.editing_field.take() else {
            return;
        };
        let text = buf.text().to_string();
        let Some(runner_idx) = ctx.data.picker_runner_index() else {
            return;
        };
        let Some(cfg) = ctx.data.config_working.as_mut() else {
            return;
        };
        match fields::set_text_value(cfg, id, &text, runner_idx) {
            Ok(()) => {
                ctx.data.config_edit_error = None;
            }
            Err(e) => {
                ctx.data.config_edit_error = Some(e);
                self.edit_buffer = Some(buf);
                self.editing_field = Some(id);
            }
        }
    }

    fn render_runner_list(&self, area: Rect, buf: &mut Buffer, data: &AppData, focus: &FocusPath) {
        let runners: Vec<&crate::ipc::protocol::RunnerStatusSnapshot> = data
            .status
            .as_ref()
            .map(|s| s.runners.iter().collect())
            .unwrap_or_default();
        if runners.is_empty() {
            let p = Paragraph::new(vec![Line::from(Span::styled(
                "Daemon up but no runners reported yet — check the General tab.",
                Style::default().fg(Color::DarkGray),
            ))])
            .block(Block::default().borders(Borders::ALL).title(" Runners "))
            .wrap(Wrap { trim: true });
            p.render(area, buf);
            return;
        }
        let picked_idx = self
            .list
            .selected_index()
            .unwrap_or(0)
            .min(runners.len() - 1);
        let items: Vec<ListItem<'_>> = runners
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let project = r.project_slug.as_deref().unwrap_or("(no project)");
                let approvals = if r.approvals_pending > 0 {
                    format!("approvals={}", r.approvals_pending)
                } else {
                    String::new()
                };
                let prefix = if i == picked_idx { "▶ " } else { "  " };
                let line = Line::from(vec![
                    Span::styled(prefix.to_string(), Style::default().fg(Color::Cyan)),
                    Span::styled(
                        format!("{:<24} ", r.name),
                        Style::default()
                            .fg(Color::White)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!("project={:<14} ", project),
                        Style::default().fg(Color::Cyan),
                    ),
                    Span::styled(
                        format!("{:<10} ", format!("{:?}", r.status)),
                        match r.status {
                            crate::cloud::protocol::RunnerStatus::Idle => {
                                Style::default().fg(Color::Green)
                            }
                            crate::cloud::protocol::RunnerStatus::Busy => {
                                Style::default().fg(Color::Yellow)
                            }
                            crate::cloud::protocol::RunnerStatus::Reconnecting
                            | crate::cloud::protocol::RunnerStatus::AwaitingReauth => {
                                Style::default().fg(Color::DarkGray)
                            }
                        },
                    ),
                    Span::styled(approvals, Style::default().fg(Color::Yellow)),
                ]);
                ListItem::new(line)
            })
            .collect();
        let total = runners.len();
        let title = format!(" Runners ({}/{}) ", picked_idx + 1, total);
        let list = List::new(items)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(border_style(is_focused(focus, CARD_RUNNER_LIST)))
                    .title(title),
            )
            .highlight_style(Style::default().add_modifier(Modifier::REVERSED));
        let mut lstate = ListState::default();
        lstate.select(Some(picked_idx));
        StatefulWidget::render(list, area, buf, &mut lstate);
    }

    fn render_settings_panel(
        &self,
        area: Rect,
        buf: &mut Buffer,
        data: &AppData,
        focus: &FocusPath,
    ) {
        let Some(working) = data.config_working.as_ref() else {
            return;
        };
        if working.runners.is_empty() {
            let placeholder = Paragraph::new(vec![
                Line::raw(""),
                Line::from(Span::styled(
                    "No selected runner",
                    Style::default().add_modifier(Modifier::BOLD),
                )),
                Line::raw(""),
                Line::from(Span::styled(
                    "Run `pidash runner add --project <PROJECT>` to register a runner.",
                    Style::default().add_modifier(Modifier::DIM),
                )),
            ])
            .alignment(Alignment::Center)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(" Settings (selected runner) "),
            )
            .wrap(Wrap { trim: false });
            placeholder.render(area, buf);
            return;
        }
        let loaded = data.config_loaded.clone();
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(0), Constraint::Length(5)])
            .split(area);
        let dirty = loaded
            .as_ref()
            .map(|l| fields::differs(l, working))
            .unwrap_or(true);
        let marker = dived_marker(focus, CARD_SETTINGS);
        let title = if dirty {
            format!(" Settings (selected runner) [unsaved] {marker}")
        } else {
            format!(" Settings (selected runner) {marker}")
        };
        let edit_buffer_str: Option<String> =
            self.edit_buffer.as_ref().map(|t| t.text().to_string());
        let p = Paragraph::new(fields::editable_lines(
            working,
            &loaded,
            self.focused_field_idx(focus),
            data.picker_runner_index().unwrap_or(0),
            edit_buffer_str.as_deref(),
        ))
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(border_style(is_in_path(focus, CARD_SETTINGS)))
                .title(title),
        )
        .wrap(Wrap { trim: false });
        p.render(chunks[0], buf);
        let footer = fields::footer(
            self.edit_buffer.is_some(),
            data.config_edit_error.as_deref(),
            data.reload_outcome.as_ref(),
        );
        footer.render(chunks[1], buf);
    }
}

fn render_unregistered_placeholder(area: Rect, buf: &mut Buffer) {
    let lines = vec![
        Line::from(Span::styled(
            "No runners configured yet.",
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        )),
        Line::raw(""),
        Line::from("Open the General tab (press [1]) to register this machine with the cloud."),
        Line::from("Once registered, runners will appear here."),
    ];
    let p = Paragraph::new(lines)
        .block(Block::default().borders(Borders::ALL).title(" Runners "))
        .wrap(Wrap { trim: true });
    p.render(area, buf);
}

fn hotkeys_card(focused: bool) -> Paragraph<'static> {
    Paragraph::new(Line::from(vec![
        Span::styled("[d] remove", Style::default().fg(Color::Red)),
        Span::raw("   ←/→ card   ↑/↓ list   ↵ edit   [w] save   [r] refresh"),
    ]))
    .block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(border_style(focused))
            .title(" Controls "),
    )
}

fn render_live_state_panel(
    area: Rect,
    buf: &mut Buffer,
    data: &AppData,
    selected_name: Option<&str>,
    focused: bool,
) {
    let snapshot =
        selected_name.and_then(|n| data.status.as_ref().and_then(|s| s.runner_by_name(n)));
    let mut lines: Vec<Line<'static>> = Vec::new();
    let Some(r) = snapshot else {
        lines.push(Line::from(Span::styled(
            "(no live state — daemon idle or runner not yet reported)",
            Style::default().fg(Color::DarkGray),
        )));
        Paragraph::new(lines)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(border_style(focused))
                    .title(" Live state "),
            )
            .wrap(Wrap { trim: true })
            .render(area, buf);
        return;
    };
    let pod = r
        .pod_id
        .map(|p| p.to_string())
        .unwrap_or_else(|| "(unassigned)".into());
    lines.push(field_kv("Pod", &pod));
    lines.push(field_kv("Heartbeat", &fmt_age(r.last_heartbeat)));
    let current_run = match &r.current_run {
        Some(run) => format!("{} ({}) · {} events", run.run_id, run.status, run.events),
        None => "(idle)".to_string(),
    };
    lines.push(field_kv("Current run", &current_run));
    if let Some(obs) = r.observability.as_ref() {
        let last_event = match (&obs.last_event_kind, obs.last_event_at) {
            (Some(k), Some(at)) => format!("{k}  ({})", fmt_age(Some(at))),
            _ => "(none)".into(),
        };
        lines.push(field_kv("Last event", &last_event));
        if let Some(s) = obs.last_event_summary.as_deref() {
            lines.push(Line::from(vec![
                Span::styled("            ", Style::default()),
                Span::styled(s.to_string(), Style::default().fg(Color::DarkGray)),
            ]));
        }
        let turns = obs
            .turn_count
            .map(|n| n.to_string())
            .unwrap_or_else(|| "—".into());
        let tokens = obs
            .tokens
            .as_ref()
            .map(|t| format!("in={} out={} total={}", t.input, t.output, t.total))
            .unwrap_or_else(|| "—".into());
        lines.push(field_kv("Turns", &turns));
        lines.push(field_kv("Tokens", &tokens));
        let agent = match (obs.agent_pid, obs.agent_subprocess_alive) {
            (Some(pid), Some(true)) => format!("pid {pid} · alive"),
            (Some(pid), Some(false)) => format!("pid {pid} · exited"),
            (Some(pid), None) => format!("pid {pid}"),
            _ => "—".into(),
        };
        lines.push(field_kv("Agent", &agent));
    } else {
        lines.push(Line::from(Span::styled(
            "(observability disabled — set agent_observability_v1=true to surface tokens/turns/last event)",
            Style::default().fg(Color::DarkGray),
        )));
    }
    Paragraph::new(lines)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(border_style(focused))
                .title(" Live state "),
        )
        .wrap(Wrap { trim: true })
        .render(area, buf);
}

fn field_kv(label: &str, value: &str) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("{label:<11} "), Style::default().fg(Color::Cyan)),
        Span::raw(value.to_string()),
    ])
}

fn fmt_age(ts: Option<chrono::DateTime<chrono::Utc>>) -> String {
    match ts {
        None => "(none)".into(),
        Some(at) => {
            let secs = (chrono::Utc::now() - at).num_seconds();
            if secs < 0 {
                "in the future?".into()
            } else if secs < 60 {
                format!("{secs}s ago")
            } else if secs < 3600 {
                format!("{}m {}s ago", secs / 60, secs % 60)
            } else {
                format!("{}h{}m ago", secs / 3600, (secs % 3600) / 60)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cloud::protocol::RunnerStatus;
    use crate::config::schema::{Config, DaemonConfig, RunnerConfig, WorkspaceSection};
    use crate::ipc::protocol::{DaemonInfo, RunnerStatusSnapshot, StatusSnapshot};
    use crate::util::paths::Paths;
    use std::path::PathBuf;
    use uuid::Uuid;

    fn paths() -> Paths {
        let root = tempfile::tempdir().expect("tempdir").keep();
        Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            runtime_dir: root.join("runtime"),
            machine_context_dir: root.join("config"),
        }
    }

    fn runner(name: &str) -> RunnerConfig {
        RunnerConfig {
            name: name.into(),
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
        }
    }

    fn config(runners: Vec<RunnerConfig>) -> Config {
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
            runners,
            cli: None,
        }
    }

    fn snapshot(name: &str) -> RunnerStatusSnapshot {
        RunnerStatusSnapshot {
            runner_id: Uuid::new_v4(),
            name: name.into(),
            project_slug: Some("TEST".into()),
            pod_id: None,
            status: RunnerStatus::Idle,
            connected: true,
            current_run: None,
            approvals_pending: 0,
            last_heartbeat: None,
            last_session_open: None,
            consecutive_bootstrap_failures: 0,
            next_retry_at: None,
            disconnect_reason: None,
            cloud_deleted_confirmations: 0,
            workspace_signed_out: false,
            readiness: None,
            observability: None,
        }
    }

    fn status(names: &[&str]) -> StatusSnapshot {
        StatusSnapshot {
            daemon: DaemonInfo {
                cloud_url: "https://pidash.example".into(),
                connected: true,
                uptime_secs: 0,
                update: None,
                run_queue: None,
            },
            runners: names.iter().map(|name| snapshot(name)).collect(),
        }
    }

    #[test]
    fn reconcile_anchors_live_list_to_config_selected_runner_name() {
        let mut data = AppData::new(paths());
        data.config_working = Some(config(vec![
            runner("claude_macmini01"),
            runner("ai_assistant"),
        ]));
        data.config_loaded = data.config_working.clone();
        data.status = Some(status(&["ai_assistant", "claude_macmini01"]));
        data.selected_runner_name = Some("claude_macmini01".to_string());

        let mut tab = RunnerStatusTab::new();
        tab.reconcile(&data);

        assert_eq!(
            tab.list.selected_id(),
            Some(&"claude_macmini01".to_string())
        );
        assert_eq!(tab.list.selected_index(), Some(1));
        assert_eq!(data.runner_index_by_name("claude_macmini01"), Some(0));
    }

    #[test]
    fn rejected_select_reanchors_highlight_to_committed_picker() {
        // A runner still in daemon status but no longer in config ("stale_c")
        // can't become the picker selection. After the rejected commit, the
        // list highlight must snap back to the committed picker instead of
        // stranding on the unselectable row (mirrors App::select_runner_by_name).
        let mut data = AppData::new(paths());
        data.config_working = Some(config(vec![runner("alpha"), runner("beta")]));
        data.config_loaded = data.config_working.clone();
        data.status = Some(status(&["alpha", "beta", "stale_c"]));
        data.selected_runner_name = Some("alpha".to_string());

        let mut tab = RunnerStatusTab::new();
        let live_ids: Vec<String> = vec!["alpha".into(), "beta".into(), "stale_c".into()];
        // User navigates the live list onto the daemon-only runner.
        tab.list.jump_to(2, &live_ids);
        assert_eq!(tab.list.selected_id(), Some(&"stale_c".to_string()));

        // Commit is rejected: the name isn't in config.
        assert!(!data.select_runner_by_name("stale_c"));

        // The fix's recovery step: reconcile back to the committed picker.
        tab.reconcile(&data);

        assert_eq!(tab.list.selected_id(), Some(&"alpha".to_string()));
        assert_eq!(data.picker_runner_name(), Some("alpha".to_string()));
    }

    fn busy(mut snap: RunnerStatusSnapshot, run_id: Uuid) -> RunnerStatusSnapshot {
        snap.status = RunnerStatus::Busy;
        snap.current_run = Some(crate::ipc::protocol::CurrentRunSummary {
            run_id,
            thread_id: None,
            status: "running".into(),
            started_at: chrono::Utc::now(),
            events: 3,
        });
        snap
    }

    fn rendered_text(tab: &RunnerStatusTab, data: &AppData) -> String {
        let area = Rect::new(0, 0, 200, 40);
        let mut buf = Buffer::empty(area);
        tab.render(area, &mut buf, data, &FocusPath::default());
        (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn test_app(p: Paths) -> crate::tui::app::App {
        use crate::tui::event_sender::AppEventSender;
        use crate::tui::tui_runtime::frame_requester::FrameScheduler;
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<AppEvent>();
        // Keep the receiver alive so follow-up Refresh sends don't error.
        std::mem::forget(rx);
        let (frame, _draw) = FrameScheduler::spawn();
        crate::tui::app::App::new(p, TabKind::RunnerStatus, AppEventSender::new(tx), frame)
    }

    /// PDASHOSS01-316: a runner the daemon appends to config.toml while the
    /// TUI is open (cloud-driven `create_runner`) must become selectable,
    /// and the Live state panel must show *its* busy run. Before the fix,
    /// `config_working` was frozen at TUI launch, so the selection was
    /// rejected and the panels stayed on the old idle runner.
    #[tokio::test]
    async fn hot_added_runner_is_selectable_and_shows_its_active_run() {
        let alpha = runner("alpha");
        let beta = runner("beta");
        let run_id = Uuid::new_v4();
        let mut app = test_app(paths());

        app.dispatch_app_event(AppEvent::ConfigUpdated(Ok(Some(config(vec![
            alpha.clone(),
        ])))))
        .await
        .unwrap();
        app.dispatch_app_event(AppEvent::StatusUpdated(Ok(status(&["alpha"]))))
            .await
            .unwrap();
        assert_eq!(app.data.picker_runner_name(), Some("alpha".to_string()));

        // Cloud creates "beta" on this machine; the daemon writes it to
        // config.toml and hot-adds it, and it picks up a run.
        app.dispatch_app_event(AppEvent::ConfigUpdated(Ok(Some(config(vec![
            alpha.clone(),
            beta.clone(),
        ])))))
        .await
        .unwrap();
        let mut live = status(&["alpha"]);
        live.runners.push(busy(snapshot("beta"), run_id));
        app.dispatch_app_event(AppEvent::StatusUpdated(Ok(live)))
            .await
            .unwrap();

        // User moves the Runners list onto "beta".
        app.dispatch_app_event(AppEvent::SelectRunnerByName("beta".into()))
            .await
            .unwrap();

        assert_eq!(app.data.picker_runner_name(), Some("beta".to_string()));
        assert_eq!(app.data.ipc.selected_runner.as_deref(), Some("beta"));
        assert_eq!(
            app.runner_status.list.selected_id(),
            Some(&"beta".to_string())
        );
        let text = rendered_text(&app.runner_status, &app.data);
        assert!(text.contains("▶ beta"), "beta must be highlighted:\n{text}");
        assert!(
            text.contains(&run_id.to_string()),
            "Live state must show beta's run:\n{text}"
        );
    }

    /// PDASHOSS01-316: a runner stripped from config.toml while the TUI is
    /// open (cloud delete → daemon `RemoveRunner`) must drop out of the
    /// picker. Before the fix the picker kept the removed runner, so the
    /// Live state panel said "no live state" while the list highlighted a
    /// different runner.
    #[tokio::test]
    async fn removed_runner_drops_out_of_picker_and_live_state_follows() {
        let alpha = runner("alpha");
        let beta = runner("beta");
        let run_id = Uuid::new_v4();
        let mut app = test_app(paths());

        app.dispatch_app_event(AppEvent::ConfigUpdated(Ok(Some(config(vec![
            beta.clone(),
            alpha.clone(),
        ])))))
        .await
        .unwrap();
        app.dispatch_app_event(AppEvent::StatusUpdated(Ok(status(&["alpha", "beta"]))))
            .await
            .unwrap();
        assert_eq!(app.data.picker_runner_name(), Some("beta".to_string()));

        // "beta" is deleted in the cloud and torn down locally; "alpha" is
        // running an agent.
        app.dispatch_app_event(AppEvent::ConfigUpdated(Ok(Some(config(vec![
            alpha.clone(),
        ])))))
        .await
        .unwrap();
        let mut live = status(&[]);
        live.runners.push(busy(snapshot("alpha"), run_id));
        app.dispatch_app_event(AppEvent::StatusUpdated(Ok(live)))
            .await
            .unwrap();

        assert_eq!(app.data.picker_runner_name(), Some("alpha".to_string()));
        assert_eq!(app.data.ipc.selected_runner.as_deref(), Some("alpha"));
        let text = rendered_text(&app.runner_status, &app.data);
        assert!(
            text.contains("▶ alpha"),
            "alpha must be highlighted:\n{text}"
        );
        assert!(
            text.contains(&run_id.to_string()),
            "Live state must show alpha's run:\n{text}"
        );
        assert!(!text.contains("no live state"), "{text}");
    }

    #[test]
    fn adopt_disk_config_keeps_unsaved_edits_across_runner_changes() {
        use crate::config::schema::AgentKind;
        let alpha = runner_with_kind("alpha", AgentKind::Codex);
        let beta = runner("beta");
        let gamma = runner("gamma");
        let mut data = AppData::new(paths());
        data.adopt_disk_config(config(vec![alpha.clone(), beta.clone()]));

        // Unsaved edit on alpha.
        data.config_working.as_mut().unwrap().runners[0].agent.kind = AgentKind::ClaudeCode;
        assert!(fields::differs(
            data.config_loaded.as_ref().unwrap(),
            data.config_working.as_ref().unwrap()
        ));

        // Disk: beta removed, gamma added.
        data.adopt_disk_config(config(vec![alpha.clone(), gamma.clone()]));

        let working = data.config_working.as_ref().unwrap();
        let ids: Vec<Uuid> = working.runners.iter().map(|r| r.runner_id).collect();
        assert_eq!(ids, vec![alpha.runner_id, gamma.runner_id]);
        assert_eq!(working.runners[0].agent.kind, AgentKind::ClaudeCode);
        assert!(fields::differs(
            data.config_loaded.as_ref().unwrap(),
            working
        ));
    }

    #[test]
    fn adopt_disk_config_takes_disk_copy_when_clean() {
        let mut alpha = runner("alpha");
        let mut data = AppData::new(paths());
        data.adopt_disk_config(config(vec![alpha.clone()]));

        alpha.pod_id = Some(Uuid::new_v4());
        data.adopt_disk_config(config(vec![alpha.clone()]));

        assert_eq!(
            data.config_working.as_ref().unwrap().runners[0].pod_id,
            alpha.pod_id
        );
    }

    fn runner_with_kind(name: &str, kind: crate::config::schema::AgentKind) -> RunnerConfig {
        let mut r = runner(name);
        r.agent.kind = kind;
        r
    }

    /// Collect the leaf ids of the settings card in the focus tree.
    fn settings_field_ids(tab: &RunnerStatusTab, data: &AppData) -> Vec<&'static str> {
        tab.focus_tree(data)
            .into_iter()
            .find(|n| n.id() == CARD_SETTINGS)
            .map(|n| n.children().iter().map(|c| c.id()).collect())
            .unwrap_or_default()
    }

    #[test]
    fn focus_tree_hides_non_selected_agent_fields() {
        use crate::config::schema::AgentKind;

        // Runner uses Claude Code — only Claude's binary/model_default should be
        // navigable; the other three agents' fields must be excluded.
        let mut data = AppData::new(paths());
        data.config_working = Some(config(vec![runner_with_kind(
            "claude_runner",
            AgentKind::ClaudeCode,
        )]));
        data.config_loaded = data.config_working.clone();
        data.status = Some(status(&["claude_runner"]));
        data.selected_runner_name = Some("claude_runner".to_string());

        let tab = RunnerStatusTab::new();
        let ids = settings_field_ids(&tab, &data);

        assert!(ids.contains(&"field:claude_binary"));
        assert!(ids.contains(&"field:claude_model_default"));
        for hidden in [
            "field:codex_binary",
            "field:codex_model_default",
            "field:cursor_binary",
            "field:cursor_model_default",
            "field:openclaw_binary",
            "field:openclaw_model_default",
        ] {
            assert!(!ids.contains(&hidden), "{hidden} should be hidden");
        }
        // Non-agent fields stay navigable.
        assert!(ids.contains(&"field:agent_kind"));
        assert!(ids.contains(&"field:runner_name"));
    }

    #[test]
    fn focus_tree_agent_fields_follow_selected_kind() {
        use crate::config::schema::AgentKind;

        for (kind, want, other) in [
            (
                AgentKind::Codex,
                "field:codex_binary",
                "field:openclaw_binary",
            ),
            (
                AgentKind::OpenClaw,
                "field:openclaw_binary",
                "field:codex_binary",
            ),
            (
                AgentKind::CursorAgent,
                "field:cursor_binary",
                "field:claude_binary",
            ),
        ] {
            let mut data = AppData::new(paths());
            data.config_working = Some(config(vec![runner_with_kind("r", kind)]));
            data.config_loaded = data.config_working.clone();
            data.status = Some(status(&["r"]));
            data.selected_runner_name = Some("r".to_string());

            let tab = RunnerStatusTab::new();
            let ids = settings_field_ids(&tab, &data);
            assert!(ids.contains(&want), "{want} should be visible for {kind:?}");
            assert!(
                !ids.contains(&other),
                "{other} should be hidden for {kind:?}"
            );
        }
    }

    #[tokio::test]
    async fn paste_routes_to_settings_edit_buffer() {
        use crate::tui::event_sender::AppEventSender;
        use crate::tui::input::keymap::KeymapRegistry;
        use crate::tui::tui_runtime::frame_requester::FrameScheduler;
        use tokio::sync::mpsc;

        let mut data = AppData::new(paths());
        let mut tab = RunnerStatusTab::new();
        tab.edit_buffer = Some(TextArea::with_text("abc"));

        let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
        let sender = AppEventSender::new(tx);
        let keymap = KeymapRegistry::new();
        let p = paths();
        let (frame, _draw) = FrameScheduler::spawn();
        let mut ctx = TabCtx {
            tx: &sender,
            data: &mut data,
            keymap: &keymap,
            paths: &p,
            frame: &frame,
        };

        let focus = FocusPath::default();
        let h = tab.handle_paste("XYZ".into(), &mut ctx, &focus);
        assert_eq!(h, KeyHandled::Consumed);
        assert_eq!(tab.edit_buffer.as_ref().unwrap().text(), "abcXYZ");
    }
}
