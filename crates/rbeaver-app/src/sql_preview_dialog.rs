//! SQL Preview Modal Dialog for persisting inline Data Grid edits.
//!
//! Displays all generated `UPDATE` / `INSERT` / `DELETE` statements with SQL syntax
//! highlighting, `Copy SQL`, `Cancel`, and `Persist` (executes atomically inside a
//! transaction off-thread via `TokioBridge`).

use std::sync::Arc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::{Disableable as _, StyledExt as _};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::Dialog;
use gpui_kit::component::input::{Editor, EditorState, TabSize};
use gpui_kit::component::label::Label;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::*;
use rbeaver_core::{
    EditSummary, EngineKind, QueryRequest, SchemaDiffSummary, check_read_only,
};
use uuid::Uuid;

use crate::pipeline::{RetryPolicy, run_db_op};
use crate::state::AppState;
use crate::ui::theme::UiTokens;

#[derive(Debug, Clone)]
enum PersistStatus {
    Idle,
    Running,
    Copied,
    Error(String),
}

type OnPersistedCallback = Arc<dyn Fn(u64, u64, &mut Window, &mut App) + Send + Sync>;

#[derive(Debug, Clone, Copy)]
enum PreviewMode {
    Dml(EditSummary),
    Ddl(SchemaDiffSummary),
}

pub struct SqlPreviewDialogView {
    app_state: Entity<AppState>,
    connection_id: Uuid,
    database: Option<String>,
    statements: Vec<String>,
    mode: PreviewMode,
    sql_editor: Entity<EditorState>,
    status: PersistStatus,
    on_persisted: OnPersistedCallback,
}

impl SqlPreviewDialogView {
    pub fn open(
        app_state: Entity<AppState>,
        connection_id: Uuid,
        database: Option<String>,
        statements: Vec<String>,
        summary: EditSummary,
        on_persisted: impl Fn(u64, u64, &mut Window, &mut App) + Send + Sync + 'static,
        window: &mut Window,
        cx: &mut App,
    ) {
        let on_persisted: OnPersistedCallback = Arc::new(on_persisted);
        let dialog_view = cx.new(|cx| {
            Self::new(
                app_state,
                connection_id,
                database,
                statements,
                PreviewMode::Dml(summary),
                on_persisted,
                window,
                cx,
            )
        });

        window.open_dialog(cx, move |dialog: Dialog, _window, _cx| {
            dialog
                .title("Preview SQL Changes")
                .w(px(680.0))
                .overlay(true)
                .overlay_closable(false)
                .child(dialog_view.clone())
        });
    }

    pub fn open_ddl(
        app_state: Entity<AppState>,
        connection_id: Uuid,
        database: Option<String>,
        statements: Vec<String>,
        summary: SchemaDiffSummary,
        on_persisted: impl Fn(u64, u64, &mut Window, &mut App) + Send + Sync + 'static,
        window: &mut Window,
        cx: &mut App,
    ) {
        let on_persisted: OnPersistedCallback = Arc::new(on_persisted);
        let dialog_view = cx.new(|cx| {
            Self::new(
                app_state,
                connection_id,
                database,
                statements,
                PreviewMode::Ddl(summary),
                on_persisted,
                window,
                cx,
            )
        });

        window.open_dialog(cx, move |dialog: Dialog, _window, _cx| {
            dialog
                .title("Persist Schema Changes — DDL SQL Preview")
                .w(px(720.0))
                .overlay(true)
                .overlay_closable(false)
                .child(dialog_view.clone())
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn new(
        app_state: Entity<AppState>,
        connection_id: Uuid,
        database: Option<String>,
        statements: Vec<String>,
        mode: PreviewMode,
        on_persisted: OnPersistedCallback,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let full_sql = statements.join("\n");
        let sql_editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("sql")
                .line_number(true)
                .soft_wrap(false)
                .tab_size(TabSize {
                    tab_size: 2,
                    hard_tabs: false,
                })
                .default_value(full_sql)
        });

        Self {
            app_state,
            connection_id,
            database,
            statements,
            mode,
            sql_editor,
            status: PersistStatus::Idle,
            on_persisted,
        }
    }

    fn copy_sql(&mut self, cx: &mut Context<Self>) {
        let sql = self.statements.join("\n");
        cx.write_to_clipboard(ClipboardItem::new_string(sql));
        self.status = PersistStatus::Copied;
        cx.notify();
    }

    fn persist_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.status, PersistStatus::Running) {
            return;
        }

        let (read_only, auto_commit, target_db) = {
            let state = self.app_state.read(cx);
            let Some(conn_cfg) = state.find_connection(self.connection_id) else {
                self.status = PersistStatus::Error("Connection profile not found.".to_string());
                cx.notify();
                return;
            };
            let (auto_commit, active_db) = match state.sessions.get(&self.connection_id) {
                Some(active) => (active.auto_commit(), active.active_database.clone()),
                None => (true, conn_cfg.default_database.clone()),
            };
            let db = self.database.clone().or(active_db);
            (conn_cfg.read_only, auto_commit, db)
        };

        // Re-verify read-only safety right before execution
        for stmt in &self.statements {
            if let Err(err) = check_read_only(stmt, read_only) {
                self.status = PersistStatus::Error(err.to_string());
                cx.notify();
                return;
            }
        }

        let statements = self.statements.clone();
        let stmt_count = statements.len();
        let in_existing_tx = !auto_commit;
        let is_ddl = matches!(self.mode, PreviewMode::Ddl(_));
        let op_label = if is_ddl {
            "Applying DDL..."
        } else {
            "Saving changes..."
        };
        self.status = PersistStatus::Running;
        cx.notify();

        let app_state = self.app_state.clone();
        let conn_id = self.connection_id;
        let db_for_op = target_db.clone();
        let (_cancel, rx) = run_db_op(
            &app_state,
            conn_id,
            op_label,
            target_db,
            RetryPolicy::NoRetryInManualTxn,
            None,
            move |session, cancel| {
                let statements = statements.clone();
                let db_opt = db_for_op.clone();
                async move {
                    if let Some(ref db_name) = db_opt
                        && let Ok(current_db) = session.active_database().await
                        && current_db.as_deref() != Some(db_name.as_str())
                    {
                        let _ = session.set_active_database(db_name).await;
                    }

                    // MySQL/MariaDB DDL causes implicit commits; execute sequentially for clear errors.
                    // PostgreSQL supports transactional DDL, so run inside execute_transaction.
                    if is_ddl
                        && matches!(session.engine(), EngineKind::MySql | EngineKind::MariaDb)
                    {
                        let mut executed = 0u64;
                        for stmt in &statements {
                            let trimmed = stmt.trim();
                            if trimmed.is_empty() {
                                continue;
                            }
                            session
                                .execute_query(
                                    QueryRequest::new(trimmed)
                                        .with_limit(1)
                                        .with_optional_database(db_opt.clone()),
                                    cancel.clone(),
                                )
                                .await?;
                            executed += 1;
                        }
                        Ok(executed)
                    } else {
                        session
                            .execute_transaction(&statements, in_existing_tx, cancel)
                            .await
                    }
                }
            },
            cx,
        );

        let conn_id_for_txn = self.connection_id;
        let app_state_for_txn = self.app_state.clone();
        let on_persisted = self.on_persisted.clone();
        cx.spawn_in(window, async move |this, cx| {
            let Ok((res, elapsed)) = rx.await else {
                return;
            };
            let elapsed_ms = elapsed.as_millis() as u64;
            let _ = this.update_in(cx, |view, window, cx| match res {
                Ok(affected) => {
                    if in_existing_tx {
                        app_state_for_txn.update(cx, |s, cx| {
                            s.record_grid_persist(conn_id_for_txn, stmt_count, affected, cx);
                        });
                    }
                    on_persisted(affected, elapsed_ms, window, cx);
                    window.close_dialog(cx);
                }
                Err(err) => {
                    let prefix = match view.mode {
                        PreviewMode::Dml(_) => "Transaction rolled back — ",
                        PreviewMode::Ddl(_) => "DDL execution failed — ",
                    };
                    view.status = PersistStatus::Error(format!("{prefix}{err}"));
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

impl Render for SqlPreviewDialogView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let is_running = matches!(self.status, PersistStatus::Running);
        let ok = UiTokens::ok_green(theme);
        let warn = UiTokens::warn_amber(theme);
        let danger = UiTokens::danger_red(theme);

        let stmt_count = self.statements.len();
        let summary_badges: Vec<AnyElement> = match self.mode {
            PreviewMode::Dml(s) => {
                let mut b = Vec::new();
                if s.updated_rows > 0 {
                    b.push(badge_chip(format!("{} UPDATE", s.updated_rows), warn));
                }
                if s.inserted_rows > 0 {
                    b.push(badge_chip(format!("{} INSERT", s.inserted_rows), ok));
                }
                if s.deleted_rows > 0 {
                    b.push(badge_chip(format!("{} DELETE", s.deleted_rows), danger));
                }
                b
            }
            PreviewMode::Ddl(s) => {
                let mut b = Vec::new();
                if s.added_columns > 0 {
                    b.push(badge_chip(format!("+{} col", s.added_columns), ok));
                }
                if s.modified_columns > 0 {
                    b.push(badge_chip(format!("~{} col", s.modified_columns), warn));
                }
                if s.dropped_columns > 0 {
                    b.push(badge_chip(format!("-{} col", s.dropped_columns), danger));
                }
                if s.added_indexes > 0 {
                    b.push(badge_chip(format!("+{} idx", s.added_indexes), ok));
                }
                if s.dropped_indexes > 0 {
                    b.push(badge_chip(format!("-{} idx", s.dropped_indexes), danger));
                }
                b
            }
        };
        let header_caption = match self.mode {
            PreviewMode::Dml(_) => {
                format!("{stmt_count} statement(s) will execute atomically inside a transaction:")
            }
            PreviewMode::Ddl(_) => {
                format!("{stmt_count} DDL statement(s) ready to apply to the database schema:")
            }
        };

        v_flex()
            .w_full()
            .gap(px(12.0))
            .pt(px(4.0))
            // Summary strip
            .child(
                h_flex()
                    .items_center()
                    .gap(px(8.0))
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(border)
                    .bg(theme.sidebar)
                    .child(Icon::new(LucideIcon::Database).small().text_color(muted))
                    .child(Label::new(header_caption).text_xs().text_color(muted))
                    .children(summary_badges),
            )
            // SQL Preview Editor (syntax highlighted)
            .child(
                div()
                    .h(px(280.0))
                    .w_full()
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(border)
                    .overflow_hidden()
                    .child(Editor::new(&self.sql_editor).bordered(false).h_full()),
            )
            // Status banner
            .children(match &self.status {
                PersistStatus::Idle => None,
                PersistStatus::Running => Some(
                    h_flex()
                        .items_center()
                        .gap(px(8.0))
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(border)
                        .child(Spinner::new().xsmall())
                        .child(Label::new("Executing transaction...").text_xs())
                        .into_any_element(),
                ),
                PersistStatus::Copied => Some(
                    h_flex()
                        .items_center()
                        .gap(px(8.0))
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(ok.opacity(0.5))
                        .bg(ok.opacity(0.10))
                        .child(Icon::new(LucideIcon::CircleCheck).small().text_color(ok))
                        .child(
                            Label::new("Copied SQL preview to clipboard")
                                .text_xs()
                                .text_color(ok),
                        )
                        .into_any_element(),
                ),
                PersistStatus::Error(err) => Some(
                    h_flex()
                        .items_center()
                        .gap(px(8.0))
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(danger.opacity(0.6))
                        .bg(danger.opacity(0.12))
                        .child(Icon::new(LucideIcon::CircleAlert).small().text_color(danger))
                        .child(Label::new(err.clone()).text_xs().text_color(danger))
                        .into_any_element(),
                ),
            })
            // Footer buttons
            .child(
                h_flex()
                    .pt(px(6.0))
                    .border_t_1()
                    .border_color(border)
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        Button::new("sql-preview-copy")
                            .small()
                            .outline()
                            .disabled(is_running)
                            .icon(Icon::new(LucideIcon::Copy).xsmall())
                            .label("Copy SQL")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.copy_sql(cx);
                            })),
                    )
                    .child(
                        h_flex()
                            .ml_auto()
                            .gap(px(8.0))
                            .child(
                                Button::new("sql-preview-cancel")
                                    .small()
                                    .ghost()
                                    .disabled(is_running)
                                    .label("Cancel")
                                    .on_click(|_, window, cx| {
                                        window.close_dialog(cx);
                                    }),
                            )
                            .child(
                                Button::new("sql-preview-persist")
                                    .small()
                                    .primary()
                                    .disabled(is_running || self.statements.is_empty())
                                    .icon(Icon::new(LucideIcon::Check).xsmall())
                                    .label("Persist")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.persist_changes(window, cx);
                                    })),
                            ),
                    ),
            )
    }
}

fn badge_chip(text: String, color: Hsla) -> AnyElement {
    div()
        .px(px(5.0))
        .py(px(1.0))
        .rounded(px(3.0))
        .bg(color.opacity(0.18))
        .child(
            Label::new(text)
                .text_xs()
                .font_semibold()
                .text_color(color),
        )
        .into_any_element()
}
