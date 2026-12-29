//! Modal dialog displaying SQL generated from selected Data Grid rows
//! (`SELECT`, `INSERT`, `UPDATE`, `DELETE`, `CREATE TABLE`) with syntax highlighting
//! and one-click clipboard copy.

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
use rbeaver_core::{EngineKind, GenerateSqlKind};
use uuid::Uuid;

use crate::pipeline::{RetryPolicy, run_db_op};
use crate::state::AppState;
use crate::ui::theme::UiTokens;

pub struct GeneratedSqlDialogView {
    kind: GenerateSqlKind,
    table_label: String,
    engine: EngineKind,
    row_count: usize,
    sql_editor: Entity<EditorState>,
    is_loading: bool,
    copied: bool,
    notice: Option<String>,
}

impl GeneratedSqlDialogView {
    pub fn open(
        kind: GenerateSqlKind,
        table_label: String,
        engine: EngineKind,
        row_count: usize,
        sql: String,
        window: &mut Window,
        cx: &mut App,
    ) {
        let dialog_view = cx.new(|cx| {
            Self::new(kind, table_label, engine, row_count, sql, false, None, window, cx)
        });

        window.open_dialog(cx, move |dialog: Dialog, _window, _cx| {
            dialog
                .title(kind.dialog_title())
                .w(px(720.0))
                .overlay(true)
                .overlay_closable(true)
                .child(dialog_view.clone())
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn open_create_table(
        app_state: Entity<AppState>,
        connection_id: Option<Uuid>,
        database: Option<String>,
        schema: Option<String>,
        table: String,
        engine: EngineKind,
        fallback_sql: String,
        window: &mut Window,
        cx: &mut App,
    ) {
        let target_db = schema.clone().or_else(|| database.clone());
        let table_label = match schema.as_deref().filter(|s| !s.is_empty()) {
            Some(s) => format!("{s}.{table}"),
            None => table.clone(),
        };

        let can_fetch_live = connection_id.is_some()
            && target_db.as_deref().is_some_and(|s| !s.is_empty())
            && !table.trim().is_empty()
            && table != "query_result";

        let initial_sql = if can_fetch_live {
            String::new()
        } else {
            fallback_sql.clone()
        };
        let initial_notice = if can_fetch_live {
            None
        } else {
            Some(
                "Generated from result column metadata (live table DDL unavailable)."
                    .to_string(),
            )
        };

        let dialog_view = cx.new(|cx| {
            Self::new(
                GenerateSqlKind::Create,
                table_label,
                engine,
                0,
                initial_sql,
                can_fetch_live,
                initial_notice,
                window,
                cx,
            )
        });

        let view_weak = dialog_view.downgrade();
        window.open_dialog(cx, move |dialog: Dialog, _window, _cx| {
            dialog
                .title(GenerateSqlKind::Create.dialog_title())
                .w(px(720.0))
                .overlay(true)
                .overlay_closable(true)
                .child(dialog_view.clone())
        });

        if can_fetch_live
            && let (Some(conn_id), Some(db_name)) = (connection_id, target_db)
        {
            let tbl_for_op = table.clone();
            let db_for_op = db_name.clone();
            let (_cancel, rx) = run_db_op(
                &app_state,
                conn_id,
                "Fetching CREATE TABLE DDL...",
                Some(db_name),
                RetryPolicy::ReconnectAndRetryOnce,
                None,
                move |session, _cancel| {
                    let db = db_for_op.clone();
                    let tbl = tbl_for_op.clone();
                    async move { session.table_ddl(&db, &tbl).await }
                },
                cx,
            );

            window
                .spawn(cx, async move |cx| {
                    let Ok((res, _elapsed)) = rx.await else {
                        let _ = cx.update(|window, cx| {
                            let _ = view_weak.update(cx, |view, cx| {
                                view.is_loading = false;
                                view.notice = Some(
                                    "Could not fetch live DDL; showing metadata-inferred CREATE TABLE."
                                        .to_string(),
                                );
                                view.sql_editor.update(cx, |ed, cx| {
                                    ed.set_value(fallback_sql, window, cx);
                                });
                                cx.notify();
                            });
                        });
                        return;
                    };

                    let _ = cx.update(|window, cx| {
                        let _ = view_weak.update(cx, |view, cx| {
                            view.is_loading = false;
                            match res {
                                Ok(ddl) if !ddl.trim().is_empty() => {
                                    let normalized = if ddl.trim_end().ends_with(';') {
                                        ddl
                                    } else {
                                        format!("{};", ddl.trim_end())
                                    };
                                    view.sql_editor.update(cx, |ed, cx| {
                                        ed.set_value(normalized, window, cx);
                                    });
                                    view.notice = None;
                                }
                                Ok(_) => {
                                    view.notice = Some(
                                        "Server returned empty DDL; showing metadata-inferred CREATE TABLE."
                                            .to_string(),
                                    );
                                    view.sql_editor.update(cx, |ed, cx| {
                                        ed.set_value(fallback_sql, window, cx);
                                    });
                                }
                                Err(err) => {
                                    view.notice = Some(format!(
                                        "Live DDL fetch failed ({err}); showing metadata-inferred CREATE TABLE."
                                    ));
                                    view.sql_editor.update(cx, |ed, cx| {
                                        ed.set_value(fallback_sql, window, cx);
                                    });
                                }
                            }
                            cx.notify();
                        });
                    });
                })
                .detach();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn new(
        kind: GenerateSqlKind,
        table_label: String,
        engine: EngineKind,
        row_count: usize,
        sql: String,
        is_loading: bool,
        notice: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let sql_editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("sql")
                .line_number(true)
                .soft_wrap(false)
                .tab_size(TabSize {
                    tab_size: 2,
                    hard_tabs: false,
                })
                .default_value(sql)
        });

        Self {
            kind,
            table_label,
            engine,
            row_count,
            sql_editor,
            is_loading,
            copied: false,
            notice,
        }
    }

    fn copy_sql(&mut self, cx: &mut Context<Self>) {
        let sql = self.sql_editor.read(cx).value().to_string();
        cx.write_to_clipboard(ClipboardItem::new_string(sql));
        self.copied = true;
        cx.notify();
    }
}

impl Render for GeneratedSqlDialogView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let ok = UiTokens::ok_green(theme);
        let accent = UiTokens::accent_blue(theme);

        let info_text = if self.kind == GenerateSqlKind::Create {
            format!("{} • {}", self.table_label, self.engine.display_name())
        } else {
            format!(
                "{} • {} • {} row(s) selected",
                self.table_label,
                self.engine.display_name(),
                self.row_count
            )
        };

        v_flex()
            .w_full()
            .gap(px(12.0))
            .pt(px(4.0))
            // Metadata strip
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
                    .child(
                        div()
                            .px(px(5.0))
                            .py(px(1.0))
                            .rounded(px(3.0))
                            .bg(accent.opacity(0.18))
                            .child(
                                Label::new(self.kind.menu_label())
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(accent),
                            ),
                    )
                    .child(Label::new(info_text).text_xs().text_color(muted).truncate()),
            )
            // SQL Editor or loading indicator
            .child(if self.is_loading {
                h_flex()
                    .h(px(300.0))
                    .w_full()
                    .items_center()
                    .justify_center()
                    .gap(px(8.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(border)
                    .child(Spinner::new().small())
                    .child(
                        Label::new("Fetching CREATE TABLE DDL...")
                            .text_xs()
                            .text_color(muted),
                    )
                    .into_any_element()
            } else {
                div()
                    .h(px(300.0))
                    .w_full()
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(border)
                    .overflow_hidden()
                    .child(Editor::new(&self.sql_editor).bordered(false).h_full())
                    .into_any_element()
            })
            // Optional fallback notice
            .children(self.notice.clone().map(|note| {
                h_flex()
                    .items_center()
                    .gap(px(6.0))
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(border)
                    .bg(theme.sidebar.opacity(0.6))
                    .child(Icon::new(LucideIcon::CircleAlert).xsmall().text_color(muted))
                    .child(Label::new(note).text_xs().text_color(muted).truncate())
                    .into_any_element()
            }))
            // Copied banner
            .children(self.copied.then(|| {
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
                        Label::new("Copied SQL to clipboard")
                            .text_xs()
                            .text_color(ok),
                    )
                    .into_any_element()
            }))
            // Footer buttons
            .child(
                h_flex()
                    .pt(px(6.0))
                    .border_t_1()
                    .border_color(border)
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        Button::new("gen-sql-close")
                            .small()
                            .ghost()
                            .label("Close")
                            .on_click(|_, window, cx| {
                                window.close_dialog(cx);
                            }),
                    )
                    .child(
                        Button::new("gen-sql-copy")
                            .small()
                            .primary()
                            .disabled(self.is_loading)
                            .icon(Icon::new(LucideIcon::Copy).xsmall())
                            .label("Copy")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.copy_sql(cx);
                            })),
                    ),
            )
    }
}
