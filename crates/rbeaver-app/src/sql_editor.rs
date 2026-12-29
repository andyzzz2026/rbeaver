//! Multi-Tab SQL Script Editor with Tree-sitter SQL syntax highlighting,
//! DBeaver-style vertical action bar, async query execution via `TokioBridge`,
//! server-side cancellation, error diagnostics, auto-save, and Query History drawer.

use std::rc::Rc;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use chrono::{DateTime, Local, Utc};
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::input::{Diagnostic, DiagnosticSeverity};
use gpui_kit::base::{Disableable as _, StyledExt as _};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::Dialog;
use gpui_kit::component::dock::{BasePanel, Panel, PanelEvent};
use gpui_kit::component::input::{
    Editor, EditorState, Input, InputEvent, InputState, Position, TabSize, highlight_characters,
};
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::resizable::{resizable_panel, v_resizable};
use gpui_kit::component::select::{SearchableVec, Select, SelectEvent, SelectState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rbeaver_core::{
    CoreError, DangerousStatement, EngineKind, EnvironmentTag, KeywordCaseMode, QueryRequest,
    ResultBatch, SqlErrorLocation, SqlStatementSpan, build_explain_sql, check_read_only,
    detect_dangerous_statements, extract_error_location, format_sql, infer_result_tab_title,
    infer_source_table_name, parse_explain_batch, split_statements, statement_at_cursor,
};
use rbeaver_storage::{LocalStore, QueryHistoryEntry, SavedScript};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::completion_provider::{
    SqlCompletionBinding, SqlCompletionProvider, trigger_smart_autocomplete,
};
use crate::data_grid::DataGridView;
use crate::explain_view::ExplainPlanView;
use crate::pipeline::{RetryPolicy, run_db_op};
use crate::state::{
    AppState, AppStateEvent, engine_short_badge, env_tag_badge, env_tag_color,
};
use crate::tokio_bridge::TokioBridge;
use crate::ui::theme::UiTokens;

pub const SQL_EDITOR_KEY_CONTEXT: &str = "SqlEditor";

fn uuid_key(id: Uuid) -> u64 {
    id.as_u128() as u64
}

actions!(
    rbeaver_sql,
    [
        ExecuteStatement,
        ExecuteScript,
        ExecuteInNewTab,
        ExplainStatement,
        CancelQuery,
        FormatSql,
        ToggleHistoryDrawer,
        TriggerAutocomplete
    ]
);

/// Registers SQL Editor keyboard shortcuts on the GPUI application.
pub fn register_keybindings(cx: &mut App) {
    cx.bind_keys([
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-enter", ExecuteInNewTab, Some(SQL_EDITOR_KEY_CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new(
            "ctrl-shift-enter",
            ExecuteInNewTab,
            Some(SQL_EDITOR_KEY_CONTEXT),
        ),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-e", ExplainStatement, Some(SQL_EDITOR_KEY_CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-e", ExplainStatement, Some(SQL_EDITOR_KEY_CONTEXT)),
        KeyBinding::new("alt-x", ExecuteScript, Some(SQL_EDITOR_KEY_CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-f", FormatSql, Some(SQL_EDITOR_KEY_CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-f", FormatSql, Some(SQL_EDITOR_KEY_CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-.", CancelQuery, Some(SQL_EDITOR_KEY_CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-.", CancelQuery, Some(SQL_EDITOR_KEY_CONTEXT)),
        KeyBinding::new("ctrl-space", TriggerAutocomplete, Some(SQL_EDITOR_KEY_CONTEXT)),
    ]);
}

/// Outcome of a single executed SQL statement inside a result tab.
#[derive(Clone)]
pub enum ResultTabOutcome {
    Grid(Entity<DataGridView>),
    Dml(Arc<ResultBatch>),
    Explain(Entity<ExplainPlanView>),
    Error(QueryErrorInfo),
}

/// Rich error payload rendered in the bottom result pane and mapped to editor diagnostics.
#[derive(Debug, Clone)]
pub struct QueryErrorInfo {
    pub message: String,
    pub code: Option<String>,
    pub sql_state: Option<String>,
    pub location: Option<SqlErrorLocation>,
    /// 0-based line number in the full editor buffer (if computed).
    pub buffer_line: Option<u32>,
    /// 0-based character column in the full editor buffer (if computed).
    pub buffer_col: Option<u32>,
}

/// One bottom result tab inside a [`SqlEditorPanel`].
/// Dropping a tab immediately deallocates its [`DataGridView`] / [`ResultBatch`].
#[derive(Clone)]
pub struct ResultTab {
    pub id: Uuid,
    pub title: SharedString,
    pub pinned: bool,
    pub executed_sql: String,
    pub elapsed_ms: u64,
    pub outcome: ResultTabOutcome,
}

/// Target selection for running a single SQL statement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedStatement {
    pub sql: String,
    pub start_byte: usize,
}

/// Resolves the SQL statement to execute for `Ctrl+Enter`:
/// uses the non-empty selection if present, otherwise the statement under `cursor_byte`.
pub fn resolve_statement_to_execute(
    full_text: &str,
    selected_range: std::ops::Range<usize>,
    cursor_byte: usize,
) -> Option<ResolvedStatement> {
    let clamped_start = selected_range.start.min(full_text.len());
    let clamped_end = selected_range.end.min(full_text.len());
    if clamped_start < clamped_end {
        let slice = &full_text[clamped_start..clamped_end];
        let trimmed = slice.trim();
        if !trimmed.is_empty() {
            let leading_ws = slice.len() - slice.trim_start().len();
            return Some(ResolvedStatement {
                sql: trimmed.to_string(),
                start_byte: clamped_start + leading_ws,
            });
        }
    }

    let span: SqlStatementSpan = statement_at_cursor(full_text, cursor_byte)?;
    Some(ResolvedStatement {
        sql: span.sql,
        start_byte: span.start_byte,
    })
}

/// Formats the DBeaver-style tab label: `<connection-name> <script-name>`.
pub fn format_editor_tab_title(connection_name: Option<&str>, script_name: &str) -> String {
    match connection_name {
        Some(name) if !name.is_empty() => {
            let short = if name.chars().count() > 22 {
                let prefix: String = name.chars().take(21).collect();
                format!("{prefix}…")
            } else {
                name.to_string()
            };
            format!("{short} {script_name}")
        }
        _ => script_name.to_string(),
    }
}

/// Computes the 0-based `(line, col)` in `full_text` for a given byte offset + optional SQL error location.
pub fn compute_buffer_error_position(
    full_text: &str,
    stmt_start_byte: usize,
    stmt_sql: &str,
    loc: SqlErrorLocation,
) -> (u32, u32) {
    let clamped_start = stmt_start_byte.min(full_text.len());
    let base_line = full_text[..clamped_start]
        .bytes()
        .filter(|&b| b == b'\n')
        .count();

    if let Some(pos_1based) = loc.char_position {
        let target_chars = pos_1based.saturating_sub(1);
        let mut line_offset = 0usize;
        let mut col_offset = 0usize;
        for (idx, ch) in stmt_sql.chars().enumerate() {
            if idx >= target_chars {
                break;
            }
            if ch == '\n' {
                line_offset += 1;
                col_offset = 0;
            } else {
                col_offset += 1;
            }
        }
        return ((base_line + line_offset) as u32, col_offset as u32);
    }

    if let Some(line_1based) = loc.line {
        let line_offset = line_1based.saturating_sub(1);
        let col_offset = loc.column.map(|c| c.saturating_sub(1)).unwrap_or(0);
        return ((base_line + line_offset) as u32, col_offset as u32);
    }

    (base_line as u32, 0)
}

/// Multi-Tab SQL Script Editor panel hosted in the Center Dock.
pub struct SqlEditorPanel {
    app_state: Entity<AppState>,
    focus_handle: FocusHandle,

    // Script identity & auto-save state
    script_id: Uuid,
    script_name: String,
    created_at: DateTime<Utc>,
    connection_id: Option<Uuid>,
    database: Option<String>,
    db_select_state: Entity<SelectState<SearchableVec<SharedString>>>,
    last_db_items: Vec<SharedString>,
    last_selected_db: Option<SharedString>,
    dirty: bool,
    save_revision: u64,
    last_saved_label: Option<SharedString>,

    // Code editor state (tree-sitter-sql) & SQL IntelliSense provider
    editor_state: Entity<EditorState>,
    completion_provider: Rc<SqlCompletionProvider>,

    // Execution state
    is_running: bool,
    execution_started_at: Option<Instant>,
    live_elapsed_ms: u64,
    running_status_text: SharedString,
    active_cancel: Option<CancellationToken>,

    // Bottom result tabs
    result_tabs: Vec<ResultTab>,
    active_result_index: usize,
    result_counter: usize,

    // Query History side drawer
    history_open: bool,
    history_only_this_conn: bool,
    history_loading: bool,
    history_search_input: Entity<InputState>,
    history_entries: Vec<QueryHistoryEntry>,

    _subscriptions: Vec<Subscription>,
}

impl Drop for SqlEditorPanel {
    fn drop(&mut self) {
        if let Some(cancel) = self.active_cancel.take() {
            cancel.cancel();
        }
    }
}

impl EventEmitter<PanelEvent> for SqlEditorPanel {}

impl Focusable for SqlEditorPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for SqlEditorPanel {
    fn panel_name(&self) -> &'static str {
        "rbeaver-sql-editor"
    }

    fn closable(&self, _cx: &App) -> bool {
        true
    }

    fn on_removed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(conn_id) = self.connection_id else {
            return;
        };
        if !self.app_state.read(cx).has_uncommitted_transaction(conn_id) {
            return;
        }
        let app_state = self.app_state.clone();
        let panel_entity = cx.entity();
        window.defer(cx, move |_window, cx| {
            app_state.update(cx, |s, cx| {
                if s.has_uncommitted_transaction(conn_id) {
                    s.request_confirm_tab_close(conn_id, panel_entity, cx);
                }
            });
        });
    }
}

impl Panel for SqlEditorPanel {
    fn tab_name(&self, cx: &App) -> Option<SharedString> {
        let conn_name = self.bound_connection_name(cx);
        Some(format_editor_tab_title(conn_name.as_deref(), &self.script_name).into())
    }

    fn title(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let conn_name = self.bound_connection_name(cx);
        let engine = self.bound_engine(cx);
        let title_text = format_editor_tab_title(conn_name.as_deref(), &self.script_name);
        let icon = match engine {
            Some(EngineKind::PostgreSql) => LucideIcon::Database,
            Some(EngineKind::MySql | EngineKind::MariaDb) => LucideIcon::Server,
            None => LucideIcon::Terminal,
        };
        let env_color = self
            .connection_id
            .and_then(|id| self.app_state.read(cx).find_connection(id))
            .map(|c| env_tag_color(c.env_tag, cx.theme().is_dark()));

        h_flex()
            .items_center()
            .gap(px(5.0))
            .child(
                Icon::new(icon)
                    .xsmall()
                    .when_some(env_color, |ic, color| ic.text_color(color)),
            )
            .child(Label::new(title_text).text_sm())
            .when(self.is_running, |row| {
                row.child(
                    div()
                        .size(px(6.0))
                        .rounded_full()
                        .bg(UiTokens::ok_green(cx.theme())),
                )
            })
            .when(!self.is_running && self.dirty, |row| {
                row.child(
                    div()
                        .size(px(5.0))
                        .rounded_full()
                        .bg(cx.theme().muted_foreground),
                )
            })
    }
}

impl SqlEditorPanel {
    /// Creates a brand-new SQL Script tab bound to the given connection/database.
    pub fn new_script(
        app_state: Entity<AppState>,
        script_name: String,
        connection_id: Option<Uuid>,
        database: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let script = SavedScript::new(script_name, connection_id, database, "");
        Self::from_saved_script(app_state, script, window, cx)
    }

    /// Restores a SQL Script tab from a persisted [`SavedScript`] in `rbeaver-storage`.
    pub fn from_saved_script(
        app_state: Entity<AppState>,
        script: SavedScript,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let initial_sql = script.sql.clone();
        let initial_engine = script
            .connection_id
            .and_then(|cid| app_state.read(cx).find_connection(cid))
            .map(|c| c.engine)
            .unwrap_or(EngineKind::PostgreSql);
        let (catalog_cache, case_mode) = {
            let st = app_state.read(cx);
            (st.catalog_cache.clone(), st.completion_case_mode)
        };
        let completion_binding = Arc::new(RwLock::new(SqlCompletionBinding {
            connection_id: script.connection_id,
            engine: initial_engine,
            active_database: script.database_name.clone(),
            case_mode,
            filter_mode: false,
            filter_columns: Vec::new(),
        }));
        let completion_provider = Rc::new(SqlCompletionProvider::new(
            app_state.downgrade(),
            catalog_cache,
            completion_binding,
        ));

        let provider_for_editor = completion_provider.clone();
        let editor_state = cx.new(|cx| {
            let mut editor = EditorState::new(window, cx)
                .language("sql")
                .line_number(true)
                .searchable(true)
                .soft_wrap(false)
                .tab_size(TabSize {
                    tab_size: 2,
                    hard_tabs: false,
                })
                .placeholder(
                    "-- Write SQL here (Ctrl+Space: Autocomplete  |  Ctrl+Enter: Run Statement  |  Alt+X: Run Script)",
                )
                .default_value(initial_sql);
            {
                let lsp = editor.lsp_mut();
                lsp.completion_provider = Some(provider_for_editor.clone());
                lsp.hover_provider = Some(provider_for_editor);
                lsp.completion_menu.max_width = px(440.0);
                lsp.set_completion_highlighter(Rc::new(highlight_characters));
            }
            editor
        });

        let history_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Filter query history...")
        });

        let db_select_state = cx.new(|cx| {
            SelectState::new(SearchableVec::new(Vec::<SharedString>::new()), None, window, cx)
                .searchable(true)
        });

        let mut subscriptions = Vec::new();

        subscriptions.push(cx.subscribe(
            &db_select_state,
            |this, _, event: &SelectEvent<SearchableVec<SharedString>>, cx| {
                let SelectEvent::Confirm(Some(db_name)) = event else {
                    return;
                };
                if this.database.as_deref() != Some(db_name.as_ref()) {
                    this.database = Some(db_name.to_string());
                    this.last_selected_db = Some(db_name.clone());
                    this.sync_completion_binding(cx);
                    this.persist_script_now(cx);
                    cx.notify();
                }
            },
        ));

        // Watch editor changes (debounced auto-save + Ctrl+Enter / Ctrl+Shift+Enter)
        subscriptions.push(cx.subscribe_in(
            &editor_state,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    this.on_editor_changed(window, cx);
                }
                InputEvent::PressEnter {
                    secondary: true,
                    shift,
                } => {
                    this.execute_current_statement(*shift, window, cx);
                }
                _ => {}
            },
        ));

        // Watch history search box changes
        subscriptions.push(cx.subscribe_in(
            &history_search_input,
            window,
            |this, _, event: &InputEvent, _window, cx| {
                if matches!(event, InputEvent::Change) && this.history_open {
                    this.load_history(cx);
                }
            },
        ));

        // Stay in sync with AppState connection/session events
        subscriptions.push(cx.subscribe_in(
            &app_state,
            window,
            |this, _, event: &AppStateEvent, window, cx| match event {
                AppStateEvent::ConnectionsChanged
                | AppStateEvent::SessionConnected { .. }
                | AppStateEvent::SessionDisconnected(_)
                | AppStateEvent::ActiveSelectionChanged => {
                    if let Some(cid) = this.connection_id
                        && this.database.is_none()
                        && let Some(db) = this
                            .app_state
                            .read(cx)
                            .sessions
                            .get(&cid)
                            .and_then(|s| s.active_database.clone())
                    {
                        this.database = Some(db);
                    }
                    this.sync_db_select(window, cx);
                    this.sync_completion_binding(cx);
                    cx.notify();
                }
                _ => {}
            },
        ));

        let mut panel = Self {
            app_state,
            focus_handle: cx.focus_handle(),
            script_id: script.id,
            script_name: script.name,
            created_at: script.created_at,
            connection_id: script.connection_id,
            database: script.database_name,
            db_select_state,
            last_db_items: Vec::new(),
            last_selected_db: None,
            dirty: false,
            save_revision: 0,
            last_saved_label: None,
            editor_state,
            completion_provider,
            is_running: false,
            execution_started_at: None,
            live_elapsed_ms: 0,
            running_status_text: "Ready".into(),
            active_cancel: None,
            result_tabs: Vec::new(),
            active_result_index: 0,
            result_counter: 0,
            history_open: false,
            history_only_this_conn: false,
            history_loading: false,
            history_search_input,
            history_entries: Vec::new(),
            _subscriptions: subscriptions,
        };
        panel.sync_db_select(window, cx);
        panel
    }

    fn sync_db_select(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let items: Vec<SharedString> = match self.connection_id {
            Some(cid) => self
                .app_state
                .read(cx)
                .sessions
                .get(&cid)
                .map(|s| {
                    s.databases
                        .iter()
                        .map(|d| SharedString::from(d.name.clone()))
                        .collect()
                })
                .unwrap_or_default(),
            None => Vec::new(),
        };
        let selected: Option<SharedString> = self.database.clone().map(SharedString::from);

        let items_changed = items != self.last_db_items;
        if items_changed {
            self.last_db_items = items.clone();
            self.db_select_state.update(cx, |sel, cx| {
                sel.set_items(SearchableVec::new(items), window, cx);
            });
        }

        if items_changed || selected != self.last_selected_db {
            self.last_selected_db = selected.clone();
            self.db_select_state.update(cx, |sel, cx| match selected {
                Some(ref db) => sel.set_selected_value(db, window, cx),
                None => sel.set_selected_index(None, window, cx),
            });
        }
    }

    fn bound_connection_name(&self, cx: &App) -> Option<String> {
        let cid = self.connection_id?;
        self.app_state
            .read(cx)
            .find_connection(cid)
            .map(|c| c.name.clone())
    }

    fn bound_engine(&self, cx: &App) -> Option<EngineKind> {
        let cid = self.connection_id?;
        self.app_state
            .read(cx)
            .find_connection(cid)
            .map(|c| c.engine)
    }

    fn sync_completion_binding(&self, cx: &App) {
        let engine = self.bound_engine(cx).unwrap_or(EngineKind::PostgreSql);
        let case_mode = self.app_state.read(cx).completion_case_mode;
        if let Ok(mut b) = self.completion_provider.binding().write() {
            b.connection_id = self.connection_id;
            b.engine = engine;
            b.active_database = self.database.clone();
            b.case_mode = case_mode;
        }
    }

    fn trigger_autocomplete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_completion_binding(cx);
        trigger_smart_autocomplete(
            self.editor_state.clone(),
            self.completion_provider.clone(),
            window,
            cx,
        );
    }

    fn on_editor_changed(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.dirty = true;
        self.save_revision = self.save_revision.wrapping_add(1);
        let target_rev = self.save_revision;

        // Clear any stale error diagnostics on edit
        self.editor_state.update(cx, |state, cx| {
            if let Some(diags) = state.diagnostics_mut() {
                diags.clear();
            }
            cx.notify();
        });

        // Debounced auto-save after 1.5 seconds of inactivity
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1500))
                .await;
            let _ = this.update(cx, |panel, cx| {
                if panel.save_revision == target_rev {
                    panel.persist_script_now(cx);
                }
            });
        })
        .detach();

        cx.notify();
    }

    /// Persists the current script draft into `rbeaver-storage` (`saved_scripts`) off-thread.
    fn persist_script_now(&mut self, cx: &mut Context<Self>) {
        let sql = self.editor_state.read(cx).value().to_string();
        let script = SavedScript {
            id: self.script_id,
            name: self.script_name.clone(),
            connection_id: self.connection_id,
            database_name: self.database.clone(),
            sql,
            created_at: self.created_at,
            updated_at: Utc::now(),
        };
        let rev = self.save_revision;

        let rx = TokioBridge::spawn_blocking(move || -> Result<(), String> {
            let store = LocalStore::open_default().map_err(|e| e.to_string())?;
            store.save_script(&script).map_err(|e| e.to_string())
        });

        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update(cx, |panel, cx| match result {
                Ok(()) => {
                    if panel.save_revision == rev {
                        panel.dirty = false;
                    }
                    panel.last_saved_label =
                        Some(format!("Saved {}", Local::now().format("%H:%M:%S")).into());
                    cx.notify();
                }
                Err(err) => {
                    tracing::warn!("Auto-save script failed: {err}");
                }
            });
        })
        .detach();
    }

    fn format_editor_sql(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let full_text = self.editor_state.read(cx).value().to_string();
        let formatted = format_sql(&full_text);
        if formatted != full_text {
            self.editor_state.update(cx, |state, cx| {
                state.set_value(formatted, window, cx);
            });
            self.on_editor_changed(window, cx);
        }
    }

    fn cancel_running_query(&mut self, cx: &mut Context<Self>) {
        if let Some(token) = &self.active_cancel {
            token.cancel();
            self.running_status_text = "Cancelling query...".into();
            self.app_state.update(cx, |s, cx| {
                s.set_status("Cancelling running SQL query...", cx);
            });
            cx.notify();
        }
    }

    fn clear_diagnostics(&mut self, cx: &mut Context<Self>) {
        self.editor_state.update(cx, |state, cx| {
            if let Some(diags) = state.diagnostics_mut() {
                diags.clear();
            }
            cx.notify();
        });
    }

    fn apply_error_diagnostic(
        &mut self,
        full_text: &str,
        stmt_start_byte: usize,
        stmt_sql: &str,
        err_info: &mut QueryErrorInfo,
        cx: &mut Context<Self>,
    ) {
        let Some(loc) = err_info.location else {
            return;
        };
        let (line, col) = compute_buffer_error_position(full_text, stmt_start_byte, stmt_sql, loc);
        err_info.buffer_line = Some(line);
        err_info.buffer_col = Some(col);

        let start = Position::new(line, col);
        let end = Position::new(line, col.saturating_add(12));
        let msg = err_info.message.clone();

        self.editor_state.update(cx, |state, cx| {
            if let Some(diags) = state.diagnostics_mut() {
                diags.clear();
                diags.push(
                    Diagnostic::new(start..end, msg)
                        .with_severity(DiagnosticSeverity::Error)
                        .with_source("SQL"),
                );
            }
            cx.notify();
        });
    }

    fn jump_to_error(&mut self, line: u32, col: u32, window: &mut Window, cx: &mut Context<Self>) {
        self.editor_state.update(cx, |state, cx| {
            state.set_cursor_position(Position::new(line, col), window, cx);
            state.focus(window, cx);
        });
    }

    /// Resolves the live session for this tab, or pushes an actionable error tab if disconnected.
    fn resolve_execution_context(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<(Uuid, EngineKind, bool, Option<String>)> {
        let Some(conn_id) = self.connection_id else {
            self.push_error_result(
                "",
                QueryErrorInfo {
                    message: "No connection bound to this SQL tab. Select a connection from the tab bar above.".to_string(),
                    code: None,
                    sql_state: None,
                    location: None,
                    buffer_line: None,
                    buffer_col: None,
                },
                false,
                cx,
            );
            return None;
        };

        let state = self.app_state.read(cx);
        let Some(conn_cfg) = state.find_connection(conn_id) else {
            self.push_error_result(
                "",
                QueryErrorInfo {
                    message: "Selected connection profile no longer exists.".to_string(),
                    code: None,
                    sql_state: None,
                    location: None,
                    buffer_line: None,
                    buffer_col: None,
                },
                false,
                cx,
            );
            return None;
        };

        let target_db = self
            .database
            .clone()
            .or_else(|| state.sessions.get(&conn_id).and_then(|s| s.active_database.clone()))
            .or_else(|| conn_cfg.default_database.clone());

        Some((conn_id, conn_cfg.engine, conn_cfg.read_only, target_db))
    }

    /// Executes the selected SQL or the single statement under the cursor (`Ctrl+Enter` / `Ctrl+Shift+Enter`).
    fn execute_current_statement(
        &mut self,
        open_in_new_tab: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_running {
            return;
        }

        let (full_text, selected_range, cursor_byte) = {
            let state = self.editor_state.read(cx);
            (
                state.value().to_string(),
                state.selected_range(),
                state.cursor(),
            )
        };

        let Some(resolved) = resolve_statement_to_execute(&full_text, selected_range, cursor_byte)
        else {
            self.app_state.update(cx, |s, cx| {
                s.set_status("No SQL statement to execute at cursor", cx);
            });
            return;
        };

        self.run_statements(full_text, vec![resolved], open_in_new_tab, window, cx);
    }

    /// Executes the entire script sequentially (`Alt+X`).
    fn execute_entire_script(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_running {
            return;
        }

        let full_text = self.editor_state.read(cx).value().to_string();
        let statements: Vec<ResolvedStatement> = split_statements(&full_text)
            .into_iter()
            .map(|s| ResolvedStatement {
                sql: s.sql,
                start_byte: s.start_byte,
            })
            .collect();

        if statements.is_empty() {
            self.app_state.update(cx, |s, cx| {
                s.set_status("SQL script is empty", cx);
            });
            return;
        }

        let open_new_per_stmt = statements.len() > 1;
        self.run_statements(full_text, statements, open_new_per_stmt, window, cx);
    }

    fn run_statements(
        &mut self,
        full_text: String,
        statements: Vec<ResolvedStatement>,
        open_in_new_tab: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((conn_id, _engine, read_only, target_db)) = self.resolve_execution_context(cx)
        else {
            return;
        };

        // Persist draft immediately before execution
        self.persist_script_now(cx);
        self.clear_diagnostics(cx);

        // Enforce strict client-side read-only guard before dispatching to Tokio
        for stmt in &statements {
            if let Err(err) = check_read_only(&stmt.sql, read_only) {
                let err_info = core_error_to_info(&err);
                self.push_error_result(&stmt.sql, err_info, open_in_new_tab, cx);
                self.app_state.update(cx, |s, cx| {
                    s.set_status("Blocked mutating SQL on Read-Only connection", cx);
                });
                return;
            }
        }

        // Smart production safety confirmation on non-Local connections
        let (env_tag, conn_name) = {
            let st = self.app_state.read(cx);
            st.find_connection(conn_id)
                .map(|c| (c.env_tag, c.name.clone()))
                .unwrap_or((EnvironmentTag::Local, conn_id.to_string()))
        };
        let sql_refs: Vec<&str> = statements.iter().map(|s| s.sql.as_str()).collect();
        let warnings = detect_dangerous_statements(&sql_refs, env_tag);
        if !warnings.is_empty() {
            self.open_danger_confirmation(
                conn_name,
                target_db,
                env_tag,
                warnings,
                full_text,
                statements,
                open_in_new_tab,
                conn_id,
                window,
                cx,
            );
            return;
        }

        self.execute_statements_confirmed(
            conn_id,
            target_db,
            full_text,
            statements,
            open_in_new_tab,
            window,
            cx,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn open_danger_confirmation(
        &mut self,
        conn_name: String,
        target_db: Option<String>,
        env_tag: EnvironmentTag,
        warnings: Vec<DangerousStatement>,
        full_text: String,
        statements: Vec<ResolvedStatement>,
        open_in_new_tab: bool,
        conn_id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let panel_entity = cx.entity().downgrade();
        let env_color = env_tag_color(env_tag, cx.theme().is_dark());
        let env_label = env_tag_badge(env_tag);
        let target_label = match &target_db {
            Some(db) => format!("{conn_name} / {db}"),
            None => conn_name,
        };
        let title = format!("Confirm Dangerous SQL on {env_label}");

        window.open_dialog(cx, move |dialog: Dialog, _window, cx| {
            let theme = cx.theme();
            let muted = theme.muted_foreground;
            let mono = theme.mono_font_family.clone();
            let pe_exec = panel_entity.clone();
            let full_exec = full_text.clone();
            let stmts_exec = statements.clone();
            let db_exec = target_db.clone();

            dialog
                .title(title.clone())
                .w(px(580.0))
                .overlay(true)
                .overlay_closable(false)
                .child(
                    v_flex()
                        .w_full()
                        .gap(px(12.0))
                        .p(px(4.0))
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(8.0))
                                .p(px(10.0))
                                .rounded(px(6.0))
                                .border_1()
                                .border_color(env_color.opacity(0.6))
                                .bg(env_color.opacity(0.12))
                                .child(
                                    Icon::new(LucideIcon::TriangleAlert)
                                        .small()
                                        .text_color(env_color),
                                )
                                .child(
                                    v_flex()
                                        .gap(px(2.0))
                                        .child(
                                            Label::new(format!(
                                                "{} potentially destructive statement(s) targeting {target_label}",
                                                warnings.len()
                                            ))
                                            .text_sm()
                                            .font_semibold(),
                                        )
                                        .child(
                                            Label::new(
                                                "Verify the SQL carefully before executing on this environment.",
                                            )
                                            .text_xs()
                                            .text_color(muted),
                                        ),
                                ),
                        )
                        .child(
                            v_flex()
                                .w_full()
                                .gap(px(8.0))
                                .children(warnings.iter().take(5).map(|w| {
                                    v_flex()
                                        .w_full()
                                        .p(px(8.0))
                                        .gap(px(4.0))
                                        .rounded(px(5.0))
                                        .border_1()
                                        .border_color(theme.border)
                                        .bg(theme.sidebar)
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .gap(px(6.0))
                                                .child(
                                                    Label::new(w.kind.short_label())
                                                        .text_xs()
                                                        .font_semibold()
                                                        .text_color(env_color),
                                                )
                                                .child(
                                                    Label::new(w.reason.clone())
                                                        .text_xs()
                                                        .text_color(muted)
                                                        .truncate(),
                                                ),
                                        )
                                        .child(
                                            Label::new(w.sql_preview.clone())
                                                .text_xs()
                                                .font_family(mono.clone())
                                                .truncate(),
                                        )
                                })),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .justify_end()
                                .gap(px(8.0))
                                .child(
                                    Button::new("danger-sql-cancel")
                                        .small()
                                        .ghost()
                                        .label("Cancel")
                                        .on_click(|_, window, cx| {
                                            window.close_dialog(cx);
                                        }),
                                )
                                .child(
                                    Button::new("danger-sql-execute")
                                        .small()
                                        .danger()
                                        .icon(Icon::new(LucideIcon::TriangleAlert).xsmall())
                                        .label("Execute Anyway")
                                        .on_click(move |_, window, cx| {
                                            let full_c = full_exec.clone();
                                            let stmts_c = stmts_exec.clone();
                                            let db_c = db_exec.clone();
                                            window.close_dialog(cx);
                                            let _ = pe_exec.update(cx, |panel, cx| {
                                                panel.execute_statements_confirmed(
                                                    conn_id,
                                                    db_c,
                                                    full_c,
                                                    stmts_c,
                                                    open_in_new_tab,
                                                    window,
                                                    cx,
                                                );
                                            });
                                        }),
                                ),
                        ),
                )
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_statements_confirmed(
        &mut self,
        conn_id: Uuid,
        target_db: Option<String>,
        full_text: String,
        statements: Vec<ResolvedStatement>,
        open_in_new_tab: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cancel = CancellationToken::new();
        self.active_cancel = Some(cancel.clone());
        self.is_running = true;
        self.execution_started_at = Some(Instant::now());
        self.live_elapsed_ms = 0;
        let total = statements.len();
        self.running_status_text = if total > 1 {
            format!("Executing script (1/{total})...").into()
        } else {
            "Executing query...".into()
        };
        let app_state = self.app_state.clone();
        app_state.update(cx, |s, cx| {
            s.set_status("Executing SQL query...", cx);
        });
        cx.notify();

        // Live elapsed timer ticking every 100ms while running
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                let keep_going = this
                    .update(cx, |panel, cx| {
                        if !panel.is_running {
                            return false;
                        }
                        if let Some(started) = panel.execution_started_at {
                            panel.live_elapsed_ms = started.elapsed().as_millis() as u64;
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();

        // Run statements sequentially through the unified DB operation pipeline.
        let statements_for_bg = statements.clone();
        let db_for_bg = target_db.clone();
        let (_cancel, rx) = run_db_op(
            &app_state,
            conn_id,
            "Executing query...",
            target_db.clone(),
            RetryPolicy::NoRetryInManualTxn,
            Some(cancel),
            move |session, cancel| {
                let stmts = statements_for_bg.clone();
                let db_opt = db_for_bg.clone();
                async move {
                    let mut outputs: Vec<(ResolvedStatement, u64, Result<ResultBatch, CoreError>)> =
                        Vec::with_capacity(stmts.len());

                    for (idx, stmt) in stmts.into_iter().enumerate() {
                        if cancel.is_cancelled() {
                            outputs.push((stmt, 0, Err(CoreError::Cancelled)));
                            break;
                        }

                        let started = Instant::now();
                        let res = session
                            .execute_query(
                                QueryRequest::new(stmt.sql.clone())
                                    .with_optional_database(db_opt.clone()),
                                cancel.clone(),
                            )
                            .await;
                        let elapsed_ms = started.elapsed().as_millis() as u64;

                        // If the very first statement fails due to a dropped connection,
                        // bubble it up so the unified pipeline reconnects and retries once.
                        if idx == 0
                            && let Err(ref err) = res
                            && err.is_connection_lost()
                            && !cancel.is_cancelled()
                        {
                            return Err(CoreError::ConnectionClosed(err.to_string()));
                        }

                        // Record every executed statement in local SQLite query history
                        let history_entry = match &res {
                            Ok(batch) => QueryHistoryEntry::success(
                                Some(conn_id),
                                db_opt.clone(),
                                stmt.sql.clone(),
                                elapsed_ms,
                                Some(batch.row_count),
                            ),
                            Err(err) => QueryHistoryEntry::failure(
                                Some(conn_id),
                                db_opt.clone(),
                                stmt.sql.clone(),
                                elapsed_ms,
                                err.to_string(),
                            ),
                        };
                        let _ = tokio::task::spawn_blocking(move || {
                            if let Ok(store) = LocalStore::open_default() {
                                let _ = store.add_query_history(&history_entry);
                            }
                        })
                        .await;

                        let is_err = res.is_err();
                        outputs.push((stmt, elapsed_ms, res));
                        if is_err {
                            break;
                        }
                    }

                    Ok(outputs)
                }
            },
            cx,
        );

        let statements_for_err = statements.clone();
        cx.spawn_in(window, async move |this, cx| {
            let outputs = match rx.await {
                Ok((Ok(out), _)) => out,
                Ok((Err(err), elapsed)) => {
                    let ms = elapsed.as_millis() as u64;
                    match statements_for_err.into_iter().next() {
                        Some(stmt) => vec![(stmt, ms, Err(err))],
                        None => Vec::new(),
                    }
                }
                Err(_) => Vec::new(),
            };
            let _ = this.update_in(cx, |panel, window, cx| {
                panel.is_running = false;
                panel.active_cancel = None;
                let total_ms = panel
                    .execution_started_at
                    .take()
                    .map(|t| t.elapsed().as_millis() as u64)
                    .unwrap_or(panel.live_elapsed_ms);
                panel.live_elapsed_ms = total_ms;

                let mut last_summary = String::new();
                for (idx, (stmt, elapsed_ms, res)) in outputs.into_iter().enumerate() {
                    let force_new = open_in_new_tab || idx > 0;
                    match res {
                        Ok(batch) => {
                            let rows = batch.row_count;
                            let affected = batch.affected_rows;
                            panel.app_state.update(cx, |s, cx| {
                                s.record_executed_statement(conn_id, &stmt.sql, affected, cx);
                            });
                            last_summary = if !batch.columns.is_empty() {
                                format!(
                                    "Fetched {rows} row(s){} in {elapsed_ms} ms",
                                    if batch.has_more { "+" } else { "" }
                                )
                            } else if let Some(aff) = affected {
                                format!("{aff} row(s) affected in {elapsed_ms} ms")
                            } else {
                                format!("Statement completed in {elapsed_ms} ms")
                            };
                            panel.push_batch_result(
                                stmt.sql,
                                batch,
                                elapsed_ms,
                                force_new,
                                window,
                                cx,
                            );
                        }
                        Err(err) => {
                            let mut err_info = core_error_to_info(&err);
                            panel.apply_error_diagnostic(
                                &full_text,
                                stmt.start_byte,
                                &stmt.sql,
                                &mut err_info,
                                cx,
                            );
                            last_summary = match err {
                                CoreError::Cancelled => {
                                    format!("Query cancelled after {elapsed_ms} ms")
                                }
                                _ => format!("Query failed ({elapsed_ms} ms)"),
                            };
                            panel.push_error_result(&stmt.sql, err_info, force_new, cx);
                        }
                    }
                }

                panel.running_status_text = last_summary.clone().into();
                panel.app_state.update(cx, |s, cx| {
                    s.last_latency_ms = Some(total_ms);
                    s.set_status(last_summary, cx);
                });

                if panel.history_open {
                    panel.load_history(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Runs `EXPLAIN` (`FORMAT=JSON` / `(ANALYZE false, FORMAT JSON)`) for the statement
    /// at the cursor/selection and opens a dedicated Explain Plan sub-tab (`Ctrl+Shift+E`).
    fn explain_current_statement(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_running {
            return;
        }

        let (full_text, selected_range, cursor_byte) = {
            let state = self.editor_state.read(cx);
            (
                state.value().to_string(),
                state.selected_range(),
                state.cursor(),
            )
        };

        let Some(resolved) = resolve_statement_to_execute(&full_text, selected_range, cursor_byte)
        else {
            self.app_state.update(cx, |s, cx| {
                s.set_status("No SQL statement to explain at cursor", cx);
            });
            return;
        };

        let Some((conn_id, engine, read_only, target_db)) = self.resolve_execution_context(cx)
        else {
            return;
        };

        let source_sql = resolved.sql.clone();
        let explain_sql = build_explain_sql(&source_sql, engine);

        if let Err(err) = check_read_only(&explain_sql, read_only) {
            let err_info = core_error_to_info(&err);
            self.push_error_result(&explain_sql, err_info, true, cx);
            return;
        }

        let cancel = CancellationToken::new();
        self.active_cancel = Some(cancel.clone());
        self.is_running = true;
        self.execution_started_at = Some(Instant::now());
        self.live_elapsed_ms = 0;
        self.running_status_text = "Generating execution plan...".into();
        let app_state = self.app_state.clone();
        app_state.update(cx, |s, cx| {
            s.set_status("Running EXPLAIN plan...", cx);
        });
        cx.notify();

        let explain_sql_bg = explain_sql.clone();
        let source_sql_bg = source_sql.clone();
        let db_bg = target_db.clone();
        let (_cancel, rx) = run_db_op(
            &app_state,
            conn_id,
            "Running EXPLAIN...",
            target_db,
            RetryPolicy::ReconnectAndRetryOnce,
            Some(cancel),
            move |session, cancel| {
                let sql = explain_sql_bg.clone();
                let db = db_bg.clone();
                async move {
                    session
                        .execute_query(
                            QueryRequest::new(sql)
                                .with_limit(200)
                                .with_optional_database(db),
                            cancel,
                        )
                        .await
                }
            },
            cx,
        );

        let explain_sql_done = explain_sql.clone();
        cx.spawn_in(window, async move |this, cx| {
            let Ok((res, elapsed)) = rx.await else {
                let _ = this.update(cx, |panel, cx| {
                    panel.is_running = false;
                    panel.active_cancel = None;
                    panel.execution_started_at = None;
                    panel.running_status_text = "EXPLAIN aborted unexpectedly".into();
                    cx.notify();
                });
                return;
            };
            let elapsed_ms = elapsed.as_millis() as u64;
            let source_sql = source_sql_bg;
            let explain_sql = explain_sql_done;
            let _ = this.update_in(cx, |panel, window, cx| {
                panel.is_running = false;
                panel.active_cancel = None;
                panel.execution_started_at = None;
                panel.live_elapsed_ms = elapsed_ms;

                match res {
                    Ok(batch) => {
                        let plan =
                            Arc::new(parse_explain_batch(engine, &source_sql, &explain_sql, &batch));
                        let node_count = plan.node_count();
                        let scan_note = if plan.has_full_table_scan {
                            " • Full table scan detected"
                        } else {
                            ""
                        };
                        let title_base = infer_source_table_name(&source_sql, &batch.columns);
                        panel.result_counter += 1;
                        let title: SharedString = match title_base {
                            Some(tbl) => format!("Explain: {tbl}").into(),
                            None => format!("Explain {}", panel.result_counter).into(),
                        };
                        let view = cx.new(|cx| ExplainPlanView::new(plan, window, cx));
                        panel.result_tabs.push(ResultTab {
                            id: Uuid::new_v4(),
                            title,
                            pinned: false,
                            executed_sql: explain_sql,
                            elapsed_ms,
                            outcome: ResultTabOutcome::Explain(view),
                        });
                        panel.active_result_index = panel.result_tabs.len() - 1;
                        let summary =
                            format!("Explain Plan ready ({node_count} nodes, {elapsed_ms} ms){scan_note}");
                        panel.running_status_text = summary.clone().into();
                        panel.app_state.update(cx, |s, cx| {
                            s.last_latency_ms = Some(elapsed_ms);
                            s.set_status(summary, cx);
                        });
                    }
                    Err(err) => {
                        let err_info = core_error_to_info(&err);
                        panel.push_error_result(&explain_sql, err_info, true, cx);
                        let summary = format!("EXPLAIN failed ({elapsed_ms} ms)");
                        panel.running_status_text = summary.clone().into();
                        panel.app_state.update(cx, |s, cx| {
                            s.set_status(summary, cx);
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn push_batch_result(
        &mut self,
        sql: String,
        batch: ResultBatch,
        elapsed_ms: u64,
        new_tab: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let batch_arc = Arc::new(batch);
        let has_columns = !batch_arc.columns.is_empty();
        let conn_id = self.connection_id;
        let db = self.database.clone();

        // Never overwrite a pinned active tab
        let can_reuse_active = !new_tab
            && !self.result_tabs.is_empty()
            && !self.result_tabs[self.active_result_index.min(self.result_tabs.len() - 1)].pinned;

        if can_reuse_active {
            let idx = self.active_result_index.min(self.result_tabs.len() - 1);
            let new_title: SharedString =
                infer_result_tab_title(&sql, &batch_arc.columns, idx + 1).into();
            let app_state = self.app_state.clone();
            let tab = &mut self.result_tabs[idx];
            tab.title = new_title;
            tab.executed_sql = sql.clone();
            tab.elapsed_ms = elapsed_ms;
            if has_columns {
                match &tab.outcome {
                    ResultTabOutcome::Grid(existing_grid) => {
                        existing_grid.update(cx, |g, cx| {
                            g.set_batch(conn_id, db, sql, batch_arc, window, cx);
                        });
                    }
                    _ => {
                        let grid = cx.new(|cx| {
                            DataGridView::new(app_state, conn_id, db, sql, batch_arc, window, cx)
                        });
                        tab.outcome = ResultTabOutcome::Grid(grid);
                    }
                }
            } else {
                tab.outcome = ResultTabOutcome::Dml(batch_arc);
            }
        } else {
            self.result_counter += 1;
            let title: SharedString =
                infer_result_tab_title(&sql, &batch_arc.columns, self.result_counter).into();
            let app_state = self.app_state.clone();
            let outcome = if has_columns {
                let grid = cx.new(|cx| {
                    DataGridView::new(app_state, conn_id, db, sql.clone(), batch_arc, window, cx)
                });
                ResultTabOutcome::Grid(grid)
            } else {
                ResultTabOutcome::Dml(batch_arc)
            };
            self.result_tabs.push(ResultTab {
                id: Uuid::new_v4(),
                title,
                pinned: false,
                executed_sql: sql,
                elapsed_ms,
                outcome,
            });
            self.active_result_index = self.result_tabs.len() - 1;
        }
        cx.notify();
    }

    fn push_error_result(
        &mut self,
        sql: &str,
        error: QueryErrorInfo,
        new_tab: bool,
        cx: &mut Context<Self>,
    ) {
        let can_reuse_active = !new_tab
            && !self.result_tabs.is_empty()
            && !self.result_tabs[self.active_result_index.min(self.result_tabs.len() - 1)].pinned;

        if can_reuse_active {
            let idx = self.active_result_index.min(self.result_tabs.len() - 1);
            let tab = &mut self.result_tabs[idx];
            tab.executed_sql = sql.to_string();
            tab.elapsed_ms = self.live_elapsed_ms;
            tab.outcome = ResultTabOutcome::Error(error);
        } else {
            self.result_counter += 1;
            let title: SharedString = format!("Error {}", self.result_counter).into();
            self.result_tabs.push(ResultTab {
                id: Uuid::new_v4(),
                title,
                pinned: false,
                executed_sql: sql.to_string(),
                elapsed_ms: self.live_elapsed_ms,
                outcome: ResultTabOutcome::Error(error),
            });
            self.active_result_index = self.result_tabs.len() - 1;
        }
        cx.notify();
    }

    fn toggle_pin_result_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(tab) = self.result_tabs.get_mut(index) {
            tab.pinned = !tab.pinned;
            cx.notify();
        }
    }

    fn close_result_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.result_tabs.len() {
            if self.result_tabs[index].pinned {
                return;
            }
            // Immediate RAII drop of the DataGridView + ResultBatch
            self.result_tabs.remove(index);
            if self.result_tabs.is_empty() {
                self.active_result_index = 0;
            } else if self.active_result_index >= self.result_tabs.len() {
                self.active_result_index = self.result_tabs.len() - 1;
            }
            cx.notify();
        }
    }

    fn toggle_history_drawer(&mut self, cx: &mut Context<Self>) {
        self.history_open = !self.history_open;
        if self.history_open {
            self.load_history(cx);
        }
        cx.notify();
    }

    fn load_history(&mut self, cx: &mut Context<Self>) {
        self.history_loading = true;
        let keyword = self.history_search_input.read(cx).value().trim().to_string();
        let conn_filter = if self.history_only_this_conn {
            self.connection_id
        } else {
            None
        };
        cx.notify();

        let rx = TokioBridge::spawn_blocking(move || -> Result<Vec<QueryHistoryEntry>, String> {
            let store = LocalStore::open_default().map_err(|e| e.to_string())?;
            if keyword.is_empty() {
                store
                    .list_query_history(conn_filter, 200)
                    .map_err(|e| e.to_string())
            } else {
                let mut entries = store
                    .search_query_history(&keyword, 200)
                    .map_err(|e| e.to_string())?;
                if let Some(cid) = conn_filter {
                    entries.retain(|e| e.connection_id == Some(cid));
                }
                Ok(entries)
            }
        });

        cx.spawn(async move |this, cx| {
            let Ok(res) = rx.await else {
                return;
            };
            let _ = this.update(cx, |panel, cx| {
                panel.history_loading = false;
                if let Ok(entries) = res {
                    panel.history_entries = entries;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn clear_history(&mut self, cx: &mut Context<Self>) {
        let conn_filter = if self.history_only_this_conn {
            self.connection_id
        } else {
            None
        };
        let rx = TokioBridge::spawn_blocking(move || -> Result<usize, String> {
            let store = LocalStore::open_default().map_err(|e| e.to_string())?;
            store
                .clear_query_history(conn_filter)
                .map_err(|e| e.to_string())
        });

        cx.spawn(async move |this, cx| {
            let Ok(Ok(_)) = rx.await else {
                return;
            };
            let _ = this.update(cx, |panel, cx| {
                panel.history_entries.clear();
                cx.notify();
            });
        })
        .detach();
    }

    fn load_sql_from_history(
        &mut self,
        sql: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editor_state.update(cx, |state, cx| {
            state.set_value(sql, window, cx);
            state.focus(window, cx);
        });
        self.on_editor_changed(window, cx);
    }

    // -------------------------------------------------------------------------
    // UI Rendering Helpers
    // -------------------------------------------------------------------------

    fn render_context_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let state = self.app_state.read(cx);

        let bound_conn = self
            .connection_id
            .and_then(|id| state.find_connection(id).cloned());
        let is_connected = self
            .connection_id
            .is_some_and(|id| state.is_connected(id));

        let conn_label: SharedString = match &bound_conn {
            Some(c) => format!(
                "{} {} ({})",
                if is_connected { "●" } else { "○" },
                c.name,
                engine_short_badge(c.engine)
            )
            .into(),
            None => "Select Connection".into(),
        };

        let db_label: SharedString = self
            .database
            .clone()
            .or_else(|| {
                self.connection_id
                    .and_then(|id| state.sessions.get(&id))
                    .and_then(|s| s.active_database.clone())
            })
            .unwrap_or_else(|| "Select DB".to_string())
            .into();

        let env_badge = bound_conn.as_ref().map(|c| {
            let color = env_tag_color(c.env_tag, theme.is_dark());
            h_flex()
                .items_center()
                .gap(px(4.0))
                .px(px(6.0))
                .py(px(1.0))
                .rounded(px(4.0))
                .border_1()
                .border_color(color.opacity(0.5))
                .bg(color.opacity(0.14))
                .child(div().size(px(5.0)).rounded_full().bg(color))
                .child(
                    Label::new(env_tag_badge(c.env_tag))
                        .text_xs()
                        .font_semibold()
                        .text_color(color),
                )
        });

        let ro_badge = bound_conn.as_ref().filter(|c| c.read_only).map(|_| {
            h_flex()
                .items_center()
                .gap(px(3.0))
                .px(px(5.0))
                .py(px(1.0))
                .rounded(px(4.0))
                .border_1()
                .border_color(border)
                .child(Icon::new(LucideIcon::Lock).xsmall().text_color(muted))
                .child(Label::new("RO").text_xs().text_color(muted))
        });

        let app_state_for_conn = self.app_state.clone();
        let panel_entity_conn = cx.entity().downgrade();
        let current_conn_id = self.connection_id;

        let is_prod = bound_conn
            .as_ref()
            .is_some_and(|c| c.env_tag.is_production());

        h_flex()
            .h(px(32.0))
            .px(px(8.0))
            .gap(px(6.0))
            .items_center()
            .when(is_prod, |row| {
                let prod_color = env_tag_color(EnvironmentTag::Production, theme.is_dark());
                row.border_t_2()
                    .border_color(prod_color)
                    .bg(prod_color.opacity(0.08))
            })
            .when(!is_prod, |row| row.bg(theme.sidebar))
            .border_b_1()
            .border_color(border)
            // Per-tab connection selector
            .child(
                Button::new(("sql-tab-conn", uuid_key(self.script_id)))
                    .xsmall()
                    .ghost()
                    .icon(Icon::new(LucideIcon::Server).xsmall())
                    .label(conn_label)
                    .dropdown_menu(move |mut menu: PopupMenu, _window, cx| {
                        let conns = app_state_for_conn.read(cx).connections.clone();
                        if conns.is_empty() {
                            menu = menu.label("No saved connections");
                        } else {
                            for c in conns {
                                let cid = c.id;
                                let is_cur = current_conn_id == Some(cid);
                                let connected = app_state_for_conn.read(cx).is_connected(cid);
                                let label = format!(
                                    "{} {} ({})",
                                    if connected { "●" } else { "○" },
                                    c.name,
                                    engine_short_badge(c.engine)
                                );
                                let st = app_state_for_conn.clone();
                                let pe = panel_entity_conn.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(label)
                                        .checked(is_cur)
                                        .on_click(move |_, window, cx| {
                                            if !st.read(cx).is_connected(cid) {
                                                st.update(cx, |s, cx| s.connect(cid, cx));
                                            }
                                            let default_db = st
                                                .read(cx)
                                                .sessions
                                                .get(&cid)
                                                .and_then(|s| s.active_database.clone())
                                                .or_else(|| {
                                                    st.read(cx)
                                                        .find_connection(cid)
                                                        .and_then(|c| c.default_database.clone())
                                                });
                                            let _ = pe.update(cx, |panel, cx| {
                                                panel.connection_id = Some(cid);
                                                panel.database = default_db;
                                                panel.sync_db_select(window, cx);
                                                panel.sync_completion_binding(cx);
                                                panel.persist_script_now(cx);
                                                cx.notify();
                                            });
                                        }),
                                );
                            }
                        }
                        menu
                    }),
            )
            // Per-tab database selector (searchable)
            .child(
                Select::new(&self.db_select_state)
                    .xsmall()
                    .appearance(false)
                    .disabled(!is_connected)
                    .icon(Icon::new(LucideIcon::Database).xsmall())
                    .placeholder(db_label)
                    .search_placeholder("Filter database...")
                    .highlight_matches(true)
                    .menu_width(px(240.0))
                    .menu_max_h(px(320.0))
                    .empty(|_, _| {
                        div()
                            .px(px(10.0))
                            .py(px(8.0))
                            .text_xs()
                            .child("No matching databases")
                    }),
            )
            .children(ro_badge)
            .children(env_badge)
            .child({
                let case_mode = state.completion_case_mode;
                let case_label = match case_mode {
                    KeywordCaseMode::MatchTyped => "Aa",
                    KeywordCaseMode::Uppercase => "AA",
                    KeywordCaseMode::Lowercase => "aa",
                };
                let app_state_for_case = self.app_state.clone();
                Button::new(("sql-case-mode", uuid_key(self.script_id)))
                    .xsmall()
                    .ghost()
                    .label(case_label)
                    .tooltip("SQL autocomplete keyword casing (Ctrl+Space)")
                    .dropdown_menu(move |menu: PopupMenu, _window, _cx| {
                        let st1 = app_state_for_case.clone();
                        let st2 = app_state_for_case.clone();
                        let st3 = app_state_for_case.clone();
                        menu.label("Autocomplete Keyword Case")
                            .item(
                                PopupMenuItem::new("Match Typed Case (Default)")
                                    .checked(case_mode == KeywordCaseMode::MatchTyped)
                                    .on_click(move |_, _, cx| {
                                        st1.update(cx, |s, cx| {
                                            s.set_completion_case_mode(
                                                KeywordCaseMode::MatchTyped,
                                                cx,
                                            );
                                        });
                                    }),
                            )
                            .item(
                                PopupMenuItem::new("UPPERCASE")
                                    .checked(case_mode == KeywordCaseMode::Uppercase)
                                    .on_click(move |_, _, cx| {
                                        st2.update(cx, |s, cx| {
                                            s.set_completion_case_mode(
                                                KeywordCaseMode::Uppercase,
                                                cx,
                                            );
                                        });
                                    }),
                            )
                            .item(
                                PopupMenuItem::new("lowercase")
                                    .checked(case_mode == KeywordCaseMode::Lowercase)
                                    .on_click(move |_, _, cx| {
                                        st3.update(cx, |s, cx| {
                                            s.set_completion_case_mode(
                                                KeywordCaseMode::Lowercase,
                                                cx,
                                            );
                                        });
                                    }),
                            )
                    })
            })
            // Right-aligned live status / elapsed timer / save timestamp
            .child(
                h_flex()
                    .ml_auto()
                    .items_center()
                    .gap(px(10.0))
                    .when(self.is_running, |row| {
                        row.child(
                            h_flex()
                                .items_center()
                                .gap(px(5.0))
                                .child(Spinner::new().xsmall())
                                .child(
                                    Label::new(format!(
                                        "{} ({:.1}s)",
                                        self.running_status_text,
                                        self.live_elapsed_ms as f64 / 1000.0
                                    ))
                                    .text_xs()
                                    .font_medium(),
                                ),
                        )
                    })
                    .when(!self.is_running, |row| {
                        row.child(
                            Label::new(self.running_status_text.clone())
                                .text_xs()
                                .text_color(muted),
                        )
                    })
                    .when_some(self.last_saved_label.clone(), |row, saved| {
                        row.child(Label::new(saved).text_xs().text_color(muted))
                    }),
            )
    }

    fn render_vertical_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let is_running = self.is_running;
        let history_open = self.history_open;

        v_flex()
            .w(px(38.0))
            .h_full()
            .py(px(6.0))
            .gap(px(4.0))
            .items_center()
            .border_r_1()
            .border_color(border)
            .bg(theme.sidebar)
            // Execute Statement (Ctrl+Enter)
            .child(
                Button::new(("sql-run-stmt", uuid_key(self.script_id)))
                    .small()
                    .ghost()
                    .disabled(is_running)
                    .icon(
                        Icon::new(LucideIcon::Play)
                            .small()
                            .text_color(UiTokens::ok_green(theme)),
                    )
                    .tooltip("Execute SQL Statement / Selection (Ctrl+Enter)")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.execute_current_statement(false, window, cx);
                    })),
            )
            // Execute Script (Alt+X)
            .child(
                Button::new(("sql-run-script", uuid_key(self.script_id)))
                    .small()
                    .ghost()
                    .disabled(is_running)
                    .icon(
                        Icon::new(LucideIcon::FastForward)
                            .small()
                            .text_color(UiTokens::ok_green(theme)),
                    )
                    .tooltip("Execute Entire Script Sequentially (Alt+X)")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.execute_entire_script(window, cx);
                    })),
            )
            // Execute in New Result Tab (Ctrl+Shift+Enter)
            .child(
                Button::new(("sql-run-new-tab", uuid_key(self.script_id)))
                    .small()
                    .ghost()
                    .disabled(is_running)
                    .icon(Icon::new(LucideIcon::FilePlus).small())
                    .tooltip("Execute Statement in New Result Tab (Ctrl+Shift+Enter)")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.execute_current_statement(true, window, cx);
                    })),
            )
            // Explain Execution Plan (Ctrl+Shift+E)
            .child(
                Button::new(("sql-explain", uuid_key(self.script_id)))
                    .small()
                    .ghost()
                    .disabled(is_running)
                    .icon(Icon::new(LucideIcon::Layers).small())
                    .tooltip("Explain Execution Plan (Ctrl+Shift+E)")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.explain_current_statement(window, cx);
                    })),
            )
            // Stop / Cancel Running Query
            .child(
                Button::new(("sql-cancel", uuid_key(self.script_id)))
                    .small()
                    .when(is_running, |b| b.danger())
                    .when(!is_running, |b| b.ghost())
                    .disabled(!is_running)
                    .icon(Icon::new(LucideIcon::Square).small())
                    .tooltip("Stop / Cancel Running Query (Ctrl+.)")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.cancel_running_query(cx);
                    })),
            )
            .child(div().w(px(20.0)).h(px(1.0)).bg(border).my(px(4.0)))
            // Format SQL (Ctrl+Shift+F)
            .child(
                Button::new(("sql-format", uuid_key(self.script_id)))
                    .small()
                    .ghost()
                    .icon(Icon::new(LucideIcon::Sparkles).small())
                    .tooltip("Format SQL (Ctrl+Shift+F)")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.format_editor_sql(window, cx);
                    })),
            )
            // Query History Drawer Toggle
            .child(
                Button::new(("sql-history", uuid_key(self.script_id)))
                    .small()
                    .when(history_open, |b| b.primary())
                    .when(!history_open, |b| b.ghost())
                    .icon(Icon::new(LucideIcon::Clock).small())
                    .tooltip("Toggle Query History Drawer")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggle_history_drawer(cx);
                    })),
            )
    }

    fn render_history_drawer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let entries = self.history_entries.clone();
        let count = entries.len();
        let panel_entity = cx.entity().downgrade();

        v_flex()
            .w(px(330.0))
            .h_full()
            .flex_shrink_0()
            .border_l_1()
            .border_color(border)
            .bg(theme.sidebar)
            // Drawer Header
            .child(
                h_flex()
                    .h(px(32.0))
                    .px(px(8.0))
                    .gap(px(4.0))
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(5.0))
                            .child(Icon::new(LucideIcon::Clock).xsmall())
                            .child(Label::new("Query History").text_xs().font_semibold()),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(2.0))
                            .child(
                                Button::new(("hist-scope", uuid_key(self.script_id)))
                                    .xsmall()
                                    .ghost()
                                    .label(if self.history_only_this_conn {
                                        "This Conn"
                                    } else {
                                        "All"
                                    })
                                    .tooltip("Toggle filter: This Connection vs All Connections")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.history_only_this_conn = !this.history_only_this_conn;
                                        this.load_history(cx);
                                    })),
                            )
                            .child(
                                Button::new(("hist-refresh", uuid_key(self.script_id)))
                                    .xsmall()
                                    .ghost()
                                    .icon(Icon::new(LucideIcon::RefreshCw).xsmall())
                                    .tooltip("Refresh History")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.load_history(cx);
                                    })),
                            )
                            .child(
                                Button::new(("hist-clear", uuid_key(self.script_id)))
                                    .xsmall()
                                    .ghost()
                                    .icon(Icon::new(LucideIcon::Trash).xsmall())
                                    .tooltip("Clear History")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.clear_history(cx);
                                    })),
                            )
                            .child(
                                Button::new(("hist-close", uuid_key(self.script_id)))
                                    .xsmall()
                                    .ghost()
                                    .icon(Icon::new(LucideIcon::X).xsmall())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.history_open = false;
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            // Search input
            .child(
                div().p(px(6.0)).border_b_1().border_color(border).child(
                    Input::new(&self.history_search_input)
                        .xsmall()
                        .cleanable(true),
                ),
            )
            // Virtualized History List
            .child(if self.history_loading {
                v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap(px(6.0))
                    .child(Spinner::new().small())
                    .child(Label::new("Loading history...").text_xs().text_color(muted))
                    .into_any_element()
            } else if count == 0 {
                v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .p(px(16.0))
                    .child(
                        Label::new("No executed queries yet")
                            .text_xs()
                            .text_color(muted),
                    )
                    .into_any_element()
            } else {
                uniform_list(
                    ("sql-history-list", uuid_key(self.script_id)),
                    count,
                    move |range, _window, cx| {
                        let theme = cx.theme();
                        let border = theme.border;
                        let muted = theme.muted_foreground;
                        let hover_bg = theme.list_hover;

                        range
                            .map(|ix| {
                                let entry = &entries[ix];
                                let sql_full = entry.sql.clone();
                                let one_line: String = entry
                                    .sql
                                    .split_whitespace()
                                    .collect::<Vec<_>>()
                                    .join(" ");
                                let preview = if one_line.chars().count() > 90 {
                                    let p: String = one_line.chars().take(89).collect();
                                    format!("{p}…")
                                } else {
                                    one_line
                                };
                                let local_time = entry
                                    .executed_at
                                    .with_timezone(&Local)
                                    .format("%H:%M:%S")
                                    .to_string();
                                let dot_color = if entry.success {
                                    UiTokens::ok_green(theme)
                                } else {
                                    UiTokens::danger_red(theme)
                                };
                                let meta = match (entry.row_count, &entry.database_name) {
                                    (Some(r), Some(db)) => {
                                        format!("{local_time} • {db} • {r} rows • {} ms", entry.execution_time_ms)
                                    }
                                    (Some(r), None) => {
                                        format!("{local_time} • {r} rows • {} ms", entry.execution_time_ms)
                                    }
                                    (None, Some(db)) => {
                                        format!("{local_time} • {db} • {} ms", entry.execution_time_ms)
                                    }
                                    (None, None) => {
                                        format!("{local_time} • {} ms", entry.execution_time_ms)
                                    }
                                };
                                let pe = panel_entity.clone();

                                v_flex()
                                    .id(("hist-item", ix))
                                    .w_full()
                                    .h(px(54.0))
                                    .px(px(8.0))
                                    .py(px(6.0))
                                    .gap(px(3.0))
                                    .justify_center()
                                    .border_b_1()
                                    .border_color(border)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(hover_bg))
                                    .on_click(move |_, window, cx| {
                                        let sql_clone = sql_full.clone();
                                        let _ = pe.update(cx, |panel, cx| {
                                            panel.load_sql_from_history(sql_clone, window, cx);
                                        });
                                    })
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap(px(6.0))
                                            .child(div().size(px(6.0)).rounded_full().bg(dot_color))
                                            .child(
                                                Label::new(meta)
                                                    .text_xs()
                                                    .text_color(muted)
                                                    .truncate(),
                                            ),
                                    )
                                    .child(
                                        Label::new(preview)
                                            .text_xs()
                                            .font_family(theme.mono_font_family.clone())
                                            .truncate(),
                                    )
                                    .into_any_element()
                            })
                            .collect()
                    },
                )
                .flex_1()
                .size_full()
                .into_any_element()
            })
    }

    fn render_result_pane(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let bg = theme.background;
        let tab_bar_bg = theme.sidebar;

        let active_tab = self.result_tabs.get(self.active_result_index);

        let telemetry_text: SharedString = match active_tab {
            Some(tab) => match &tab.outcome {
                ResultTabOutcome::Grid(grid) => {
                    let batch = grid.read(cx).batch();
                    let mem_kb = batch.estimated_memory_bytes() as f64 / 1024.0;
                    format!(
                        "{}{} rows  •  {} cols  •  {:.1} KB RAM",
                        batch.row_count,
                        if batch.has_more { "+" } else { "" },
                        batch.columns.len(),
                        mem_kb
                    )
                    .into()
                }
                ResultTabOutcome::Dml(batch) => {
                    if let Some(aff) = batch.affected_rows {
                        format!("{aff} row(s) affected  •  {} ms", tab.elapsed_ms).into()
                    } else {
                        format!("Completed in {} ms", tab.elapsed_ms).into()
                    }
                }
                ResultTabOutcome::Explain(view) => {
                    let plan = view.read(cx).plan();
                    match plan.total_cost {
                        Some(cost) => format!(
                            "{} node(s)  •  Cost {cost:.2}  •  {} ms",
                            plan.node_count(),
                            tab.elapsed_ms
                        )
                        .into(),
                        None => format!("{} node(s)  •  {} ms", plan.node_count(), tab.elapsed_ms)
                            .into(),
                    }
                }
                ResultTabOutcome::Error(_) => format!("Error ({} ms)", tab.elapsed_ms).into(),
            },
            None => "No results yet — press Ctrl+Enter to run statement".into(),
        };

        v_flex()
            .size_full()
            .bg(bg)
            // Result Tab Strip
            .child(
                h_flex()
                    .h(px(30.0))
                    .px(px(6.0))
                    .gap(px(4.0))
                    .items_center()
                    .border_b_1()
                    .border_color(border)
                    .bg(tab_bar_bg)
                    .children(self.result_tabs.iter().enumerate().map(|(idx, tab)| {
                        let is_active = idx == self.active_result_index;
                        let is_error = matches!(tab.outcome, ResultTabOutcome::Error(_));
                        let is_pinned = tab.pinned;
                        let tab_bg = if is_active { bg } else { tab_bar_bg };
                        let icon = match tab.outcome {
                            ResultTabOutcome::Error(_) => LucideIcon::CircleAlert,
                            ResultTabOutcome::Explain(_) => LucideIcon::Layers,
                            _ => LucideIcon::Table,
                        };
                        let pin_color = if is_pinned {
                            UiTokens::warn_amber(theme)
                        } else {
                            muted.opacity(0.6)
                        };

                        h_flex()
                            .id(("res-tab", uuid_key(tab.id)))
                            .h(px(24.0))
                            .px(px(8.0))
                            .gap(px(5.0))
                            .items_center()
                            .rounded(px(4.0))
                            .border_1()
                            .border_color(if is_active { border } else { hsla(0.0, 0.0, 0.0, 0.0) })
                            .bg(tab_bg)
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.active_result_index = idx;
                                cx.notify();
                            }))
                            .child(
                                Icon::new(icon).xsmall().text_color(if is_error {
                                    UiTokens::danger_red(theme)
                                } else {
                                    muted
                                }),
                            )
                            .child(Label::new(tab.title.clone()).text_xs())
                            // Pin / Unpin button
                            .child(
                                div()
                                    .id(("res-tab-pin", uuid_key(tab.id)))
                                    .px(px(2.0))
                                    .rounded(px(3.0))
                                    .hover(|s| s.bg(border))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.toggle_pin_result_tab(idx, cx);
                                        cx.stop_propagation();
                                    }))
                                    .child(Icon::new(LucideIcon::Pin).xsmall().text_color(pin_color)),
                            )
                            // Close button (disabled/hidden while pinned)
                            .when(!is_pinned, |row| {
                                row.child(
                                    div()
                                        .id(("res-tab-close", uuid_key(tab.id)))
                                        .px(px(2.0))
                                        .rounded(px(3.0))
                                        .hover(|s| s.bg(border))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.close_result_tab(idx, cx);
                                            cx.stop_propagation();
                                        }))
                                        .child(Icon::new(LucideIcon::X).xsmall().text_color(muted)),
                                )
                            })
                    }))
                    .child(
                        Label::new(telemetry_text)
                            .ml_auto()
                            .text_xs()
                            .text_color(muted),
                    ),
            )
            // Result Body
            .child(div().flex_1().min_h_0().size_full().child(
                if self.is_running && self.result_tabs.is_empty() {
                    self.render_running_placeholder(cx).into_any_element()
                } else if let Some(tab) = active_tab {
                    match &tab.outcome {
                        ResultTabOutcome::Error(err) => {
                            self.render_error_banner(err, &tab.executed_sql, cx)
                                .into_any_element()
                        }
                        ResultTabOutcome::Dml(batch) => self
                            .render_dml_summary(batch, &tab.executed_sql, tab.elapsed_ms, cx)
                            .into_any_element(),
                        ResultTabOutcome::Explain(view) => view.clone().into_any_element(),
                        ResultTabOutcome::Grid(grid) => grid.clone().into_any_element(),
                    }
                } else {
                    v_flex()
                        .size_full()
                        .items_center()
                        .justify_center()
                        .gap(px(6.0))
                        .child(Icon::new(LucideIcon::Table).large().text_color(muted))
                        .child(
                            Label::new("Execute a query to inspect results")
                                .text_sm()
                                .text_color(muted),
                        )
                        .child(
                            Label::new(
                                "Ctrl+Enter: Run statement  •  Alt+X: Run script  •  Ctrl+Shift+Enter: New result tab",
                            )
                            .text_xs()
                            .text_color(muted),
                        )
                        .into_any_element()
                },
            ))
    }

    fn render_running_placeholder(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap(px(10.0))
            .child(Spinner::new().large())
            .child(
                Label::new(format!(
                    "{} ({:.1}s)",
                    self.running_status_text,
                    self.live_elapsed_ms as f64 / 1000.0
                ))
                .text_sm()
                .font_medium(),
            )
            .child(
                Label::new("Streaming rows off-thread via TokioBridge — UI remains responsive")
                    .text_xs()
                    .text_color(muted),
            )
            .child(
                Button::new(("res-cancel-btn", uuid_key(self.script_id)))
                    .small()
                    .danger()
                    .icon(Icon::new(LucideIcon::Square).xsmall())
                    .label("Cancel Query")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.cancel_running_query(cx);
                    })),
            )
    }

    fn render_error_banner(
        &self,
        err: &QueryErrorInfo,
        executed_sql: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let danger = UiTokens::danger_red(theme);
        let jump_pos = err.buffer_line.zip(err.buffer_col);

        let mut badges: Vec<SharedString> = Vec::new();
        if let Some(state) = &err.sql_state {
            badges.push(format!("SQLSTATE {state}").into());
        }
        if let Some(code) = &err.code {
            badges.push(format!("Code {code}").into());
        }
        if let Some(loc) = err.location {
            if let Some(line) = loc.line {
                badges.push(format!("Line {line}").into());
            }
            if let Some(pos) = loc.char_position {
                badges.push(format!("Pos {pos}").into());
            }
        }

        v_flex()
            .size_full()
            .p(px(14.0))
            .gap(px(10.0))
            .child(
                v_flex()
                    .w_full()
                    .p(px(12.0))
                    .gap(px(8.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(danger.opacity(0.65))
                    .bg(danger.opacity(0.10))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(Icon::new(LucideIcon::CircleAlert).small().text_color(danger))
                            .child(
                                Label::new("Query Execution Error")
                                    .text_sm()
                                    .font_semibold()
                                    .text_color(danger),
                            )
                            .children(badges.into_iter().map(|b| {
                                div()
                                    .px(px(6.0))
                                    .py(px(1.0))
                                    .rounded(px(4.0))
                                    .border_1()
                                    .border_color(danger.opacity(0.45))
                                    .bg(danger.opacity(0.15))
                                    .child(Label::new(b).text_xs().text_color(danger))
                            }))
                            .when_some(jump_pos, |row, (line, col)| {
                                row.child(
                                    Button::new(("jump-to-err", uuid_key(self.script_id)))
                                        .ml_auto()
                                        .xsmall()
                                        .ghost()
                                        .label(format!("Jump to Ln {}, Col {}", line + 1, col + 1))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.jump_to_error(line, col, window, cx);
                                        })),
                                )
                            }),
                    )
                    .child(
                        Label::new(err.message.clone())
                            .text_sm()
                            .font_family(theme.mono_font_family.clone()),
                    ),
            )
            .when(!executed_sql.trim().is_empty(), |col| {
                col.child(
                    v_flex()
                        .p(px(10.0))
                        .gap(px(4.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(border)
                        .bg(theme.sidebar)
                        .child(Label::new("Executed SQL").text_xs().text_color(muted))
                        .child(
                            Label::new(executed_sql.to_string())
                                .text_xs()
                                .font_family(theme.mono_font_family.clone())
                                .text_color(muted),
                        ),
                )
            })
    }

    fn render_dml_summary(
        &self,
        batch: &ResultBatch,
        executed_sql: &str,
        elapsed_ms: u64,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let ok_color = UiTokens::ok_green(theme);
        let headline = batch
            .message
            .clone()
            .or_else(|| batch.affected_rows.map(|n| format!("{n} row(s) affected")))
            .unwrap_or_else(|| "Statement executed successfully".to_string());

        v_flex()
            .size_full()
            .p(px(14.0))
            .gap(px(10.0))
            .child(
                h_flex()
                    .p(px(12.0))
                    .gap(px(10.0))
                    .items_center()
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(ok_color.opacity(0.5))
                    .bg(ok_color.opacity(0.10))
                    .child(Icon::new(LucideIcon::CircleCheck).small().text_color(ok_color))
                    .child(
                        v_flex()
                            .gap(px(2.0))
                            .child(Label::new(headline).text_sm().font_semibold())
                            .child(
                                Label::new(format!("Execution time: {elapsed_ms} ms"))
                                    .text_xs()
                                    .text_color(muted),
                            ),
                    ),
            )
            .when(!executed_sql.trim().is_empty(), |col| {
                col.child(
                    v_flex()
                        .p(px(10.0))
                        .gap(px(4.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(border)
                        .bg(theme.sidebar)
                        .child(Label::new("Executed SQL").text_xs().text_color(muted))
                        .child(
                            Label::new(executed_sql.to_string())
                                .text_xs()
                                .font_family(theme.mono_font_family.clone())
                                .text_color(muted),
                        ),
                )
            })
    }
}

fn core_error_to_info(err: &CoreError) -> QueryErrorInfo {
    match err {
        CoreError::QueryFailed {
            message,
            code,
            sql_state,
        } => QueryErrorInfo {
            location: extract_error_location(message),
            message: message.clone(),
            code: code.clone(),
            sql_state: sql_state.clone(),
            buffer_line: None,
            buffer_col: None,
        },
        other => {
            let msg = other.to_string();
            QueryErrorInfo {
                location: extract_error_location(&msg),
                message: msg,
                code: None,
                sql_state: None,
                buffer_line: None,
                buffer_col: None,
            }
        }
    }
}

impl Render for SqlEditorPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let bg = theme.background;
        let history_open = self.history_open;

        let top_editor_area = h_flex()
            .size_full()
            .min_h_0()
            .child(self.render_vertical_toolbar(cx))
            .child(
                div().flex_1().min_w_0().h_full().child(
                    Editor::new(&self.editor_state)
                        .bordered(false)
                        .size_full(),
                ),
            )
            .when(history_open, |row| row.child(self.render_history_drawer(cx)));

        let bottom_result_area = self.render_result_pane(cx);

        v_flex()
            .key_context(SQL_EDITOR_KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &ExecuteStatement, window, cx| {
                this.execute_current_statement(false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ExecuteScript, window, cx| {
                this.execute_entire_script(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ExecuteInNewTab, window, cx| {
                this.execute_current_statement(true, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ExplainStatement, window, cx| {
                this.explain_current_statement(window, cx);
            }))
            .on_action(cx.listener(|this, _: &CancelQuery, _, cx| {
                this.cancel_running_query(cx);
            }))
            .on_action(cx.listener(|this, _: &FormatSql, window, cx| {
                this.format_editor_sql(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleHistoryDrawer, _, cx| {
                this.toggle_history_drawer(cx);
            }))
            .on_action(cx.listener(|this, _: &TriggerAutocomplete, window, cx| {
                this.trigger_autocomplete(window, cx);
            }))
            .size_full()
            .bg(bg)
            .child(self.render_context_header(cx))
            .child(
                div().flex_1().min_h_0().size_full().child(
                    v_resizable(("sql-editor-split", uuid_key(self.script_id)))
                        .child(
                            resizable_panel()
                                .size(px(340.0))
                                .size_range(px(140.0)..px(1200.0))
                                .child(top_editor_area),
                        )
                        .child(
                            resizable_panel()
                                .size_range(px(120.0)..px(1200.0))
                                .child(bottom_result_area),
                        ),
                ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        compute_buffer_error_position, format_editor_tab_title, resolve_statement_to_execute,
    };
    use rbeaver_core::SqlErrorLocation;

    #[test]
    fn resolves_selection_over_cursor_statement() {
        let sql = "SELECT 1;\nSELECT id, name FROM users;";
        let sel_start = sql.find("SELECT id").unwrap();
        let sel_end = sql.len() - 1;
        let resolved = resolve_statement_to_execute(sql, sel_start..sel_end, 0)
            .expect("should resolve selected text");
        assert_eq!(resolved.sql, "SELECT id, name FROM users");
        assert_eq!(resolved.start_byte, sel_start);
    }

    #[test]
    fn resolves_statement_under_cursor_when_no_selection() {
        let sql = "SELECT 1;\nSELECT 2;\nSELECT 3;";
        let cursor = sql.find("SELECT 2").unwrap() + 3;
        let resolved = resolve_statement_to_execute(sql, cursor..cursor, cursor)
            .expect("should resolve statement at cursor");
        assert_eq!(resolved.sql, "SELECT 2");
    }

    #[test]
    fn formats_d_beaver_style_tab_title() {
        assert_eq!(
            format_editor_tab_title(Some("cluster-main-prod-ro"), "Script-148"),
            "cluster-main-prod-ro Script-148"
        );
        assert_eq!(format_editor_tab_title(None, "Script-1"), "Script-1");
        let long = format_editor_tab_title(Some("very-long-production-cluster-name-01"), "Script-2");
        assert!(long.contains("…"));
        assert!(long.ends_with("Script-2"));
    }

    #[test]
    fn computes_buffer_error_position_for_second_statement() {
        let full = "SELECT 1;\n\nSELECT *\nFORM users;";
        let stmt_start = full.find("SELECT *").unwrap();
        let stmt = "SELECT *\nFORM users";
        let loc = SqlErrorLocation {
            line: Some(2),
            column: Some(1),
            char_position: None,
        };
        // Full text lines: 0="SELECT 1;", 1="", 2="SELECT *", 3="FORM users;"
        assert_eq!(compute_buffer_error_position(full, stmt_start, stmt, loc), (3, 0));
    }
}
