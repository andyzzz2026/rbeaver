//! Table Detail Designer Panel (Phase 07).
//!
//! Provides two top-level tabs:
//! - `Properties`: Left vertical sub-tabs for `Columns`, `Indexes`, `Constraints / FKs`,
//!   `Triggers`, and `DDL / Source`, with visual Create/Edit/Drop Column and Create/Drop Index
//!   staging (`TableSchemaBuffer`) backed by dialect-specific DDL SQL Preview (`Save`/`Cancel`).
//! - `Data`: Directly embeds the Phase 05–06 `DataGridView` (Filter Bar, Header Sort,
//!   Pagination, Value Inspector, Inline Editing, Export) for `SELECT * FROM <table>`.

use std::sync::Arc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::{Disableable as _, StyledExt as _};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::Dialog;
use gpui_kit::component::dock::{BasePanel, Panel, PanelEvent};
use gpui_kit::component::input::{Editor, EditorState, Input, InputState, TabSize};
use gpui_kit::component::label::Label;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rbeaver_core::{
    CheckConstraintInfo, ColumnDefinition, DEFAULT_FETCH_LIMIT, EngineKind, ForeignKeyInfo,
    IndexInfo, QueryRequest, RowDiffState, TableSchemaBuffer, TriggerInfo,
    combine_data_type_and_length, format_compact_size, rewrite_query_for_grid,
    split_data_type_and_length,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::data_grid::DataGridView;
use crate::pipeline::{RetryPolicy, run_db_op};
use crate::sql_preview_dialog::SqlPreviewDialogView;
use crate::state::AppState;
use crate::ui::components::{
    badge_pill, badge_pill_with_icon, diff_badge, hdr_cell, null_pill, segmented_tab,
    segmented_tab_group, val_fixed, val_flex, vertical_nav_item,
};
use crate::ui::theme::UiTokens;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TableTopTab {
    Properties,
    Data,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PropertySubTab {
    Columns,
    Indexes,
    Constraints,
    Triggers,
    Ddl,
}

impl PropertySubTab {
    const ALL: [Self; 5] = [
        Self::Columns,
        Self::Indexes,
        Self::Constraints,
        Self::Triggers,
        Self::Ddl,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Columns => "Columns",
            Self::Indexes => "Indexes",
            Self::Constraints => "Constraints / FKs",
            Self::Triggers => "Triggers",
            Self::Ddl => "DDL / Source",
        }
    }

    fn icon(self) -> LucideIcon {
        match self {
            Self::Columns => LucideIcon::Columns3,
            Self::Indexes => LucideIcon::KeyRound,
            Self::Constraints => LucideIcon::Link2,
            Self::Triggers => LucideIcon::Zap,
            Self::Ddl => LucideIcon::CodeXml,
        }
    }
}

/// Center Dock panel for inspecting and designing a single database table.
pub struct TableDesignerPanel {
    panel_id: Uuid,
    app_state: Entity<AppState>,
    focus_handle: FocusHandle,
    connection_id: Uuid,
    database: String,
    schema: Option<String>,
    table: String,
    engine: EngineKind,

    top_tab: TableTopTab,
    prop_tab: PropertySubTab,

    // Server metadata
    columns: Vec<ColumnDefinition>,
    indexes: Vec<IndexInfo>,
    foreign_keys: Vec<ForeignKeyInfo>,
    check_constraints: Vec<CheckConstraintInfo>,
    triggers: Vec<TriggerInfo>,
    table_ddl: String,
    ddl_editor: Entity<EditorState>,
    ddl_copied: bool,

    // Staged DDL diff buffer
    schema_buffer: TableSchemaBuffer,
    selected_col_row: Option<usize>,
    selected_idx_row: Option<usize>,
    selected_trigger_row: Option<usize>,

    // Loading & error state for Properties
    meta_loaded: bool,
    loading_meta: bool,
    meta_error: Option<String>,
    meta_fetch_gen: u64,

    // Embedded Data Grid (`Data` tab)
    data_grid: Option<Entity<DataGridView>>,
    loading_data: bool,
    data_error: Option<String>,
    data_cancel: Option<CancellationToken>,
    data_fetch_gen: u64,
}

impl Drop for TableDesignerPanel {
    fn drop(&mut self) {
        if let Some(cancel) = self.data_cancel.take() {
            cancel.cancel();
        }
    }
}

impl EventEmitter<PanelEvent> for TableDesignerPanel {}

impl Focusable for TableDesignerPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for TableDesignerPanel {
    fn panel_name(&self) -> &'static str {
        "rbeaver-table-designer"
    }

    fn closable(&self, _cx: &App) -> bool {
        true
    }
}

impl Panel for TableDesignerPanel {
    fn tab_name(&self, _cx: &App) -> Option<SharedString> {
        let dirty = if self.schema_buffer.is_dirty() { "*" } else { "" };
        let ns = self.schema.as_deref().unwrap_or(&self.database);
        Some(format!("{dirty}{ns}.{}", self.table).into())
    }

    fn title(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let dirty = if self.schema_buffer.is_dirty() { "*" } else { "" };
        let ns = self.schema.as_deref().unwrap_or(&self.database);
        h_flex()
            .items_center()
            .gap(px(6.0))
            .child(Icon::new(LucideIcon::Table2).small())
            .child(Label::new(format!("{dirty}{ns}.{}", self.table)).text_sm())
    }

    fn inner_padding(&self, _cx: &App) -> bool {
        false
    }
}

impl TableDesignerPanel {
    pub fn new(
        app_state: Entity<AppState>,
        connection_id: Uuid,
        database: String,
        schema: Option<String>,
        table: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let engine = app_state
            .read(cx)
            .find_connection(connection_id)
            .map(|c| c.engine)
            .unwrap_or(EngineKind::MySql);

        let ddl_editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("sql")
                .line_number(true)
                .soft_wrap(false)
                .tab_size(TabSize {
                    tab_size: 2,
                    hard_tabs: false,
                })
                .default_value("-- Loading table DDL...")
        });

        let mut panel = Self {
            panel_id: Uuid::new_v4(),
            app_state,
            focus_handle: cx.focus_handle(),
            connection_id,
            database,
            schema,
            table,
            engine,
            top_tab: TableTopTab::Data,
            prop_tab: PropertySubTab::Columns,
            columns: Vec::new(),
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
            check_constraints: Vec::new(),
            triggers: Vec::new(),
            table_ddl: String::new(),
            ddl_editor,
            ddl_copied: false,
            schema_buffer: TableSchemaBuffer::new(),
            selected_col_row: None,
            selected_idx_row: None,
            selected_trigger_row: None,
            meta_loaded: false,
            loading_meta: false,
            meta_error: None,
            meta_fetch_gen: 0,
            data_grid: None,
            loading_data: false,
            data_error: None,
            data_cancel: None,
            data_fetch_gen: 0,
        };
        // Default tab is `Data` — lazy-load schema metadata only when switching to `Properties`.
        panel.load_table_data(window, cx);
        panel
    }

    fn is_read_only(&self, cx: &App) -> bool {
        self.app_state
            .read(cx)
            .find_connection(self.connection_id)
            .is_some_and(|c| c.read_only)
    }

    fn load_metadata(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.meta_fetch_gen = self.meta_fetch_gen.wrapping_add(1);
        let gen_id = self.meta_fetch_gen;
        self.loading_meta = true;
        self.meta_error = None;
        cx.notify();

        let db = self.database.clone();
        let ns = self.schema.clone().unwrap_or_else(|| self.database.clone());
        let tbl = self.table.clone();
        let app_state = self.app_state.clone();
        let conn_id = self.connection_id;

        // Execute all 6 table metadata queries concurrently through the unified pipeline.
        let (_cancel, rx) = run_db_op(
            &app_state,
            conn_id,
            "Loading table metadata...",
            Some(db.clone()),
            RetryPolicy::ReconnectAndRetryOnce,
            None,
            move |session, _cancel| {
                let db = db.clone();
                let ns = ns.clone();
                let tbl = tbl.clone();
                async move {
                    let (cols_res, idxs_res, fks_res, checks_res, trigs_res, ddl_res) = tokio::join!(
                        session.list_columns_in_db(&db, &ns, &tbl),
                        session.list_indexes_in_db(&db, &ns, &tbl),
                        session.list_foreign_keys_in_db(&db, &ns, &tbl),
                        session.list_check_constraints_in_db(&db, &ns, &tbl),
                        session.list_triggers_in_db(&db, &ns, Some(&tbl)),
                        session.table_ddl_in_db(&db, &ns, &tbl),
                    );
                    let cols = cols_res?;
                    let idxs = idxs_res.unwrap_or_default();
                    let fks = fks_res.unwrap_or_default();
                    let checks = checks_res.unwrap_or_default();
                    let trigs = trigs_res.unwrap_or_default();
                    let ddl = ddl_res.unwrap_or_else(|e| format!("-- Failed to fetch DDL: {e}"));
                    Ok((cols, idxs, fks, checks, trigs, ddl))
                }
            },
            cx,
        );

        cx.spawn_in(window, async move |this, cx| {
            let (res, _elapsed) = rx.await.unwrap_or_else(|_| {
                (
                    Err(rbeaver_core::CoreError::ConnectionFailed(
                        "Background metadata load was aborted".to_string(),
                    )),
                    std::time::Duration::ZERO,
                )
            });
            let _ = this.update_in(cx, |panel, window, cx| {
                if panel.meta_fetch_gen != gen_id {
                    return;
                }
                panel.loading_meta = false;
                match res {
                    Ok((cols, idxs, fks, checks, trigs, ddl)) => {
                        panel.meta_loaded = true;
                        panel.columns = cols;
                        panel.indexes = idxs;
                        panel.foreign_keys = fks;
                        panel.check_constraints = checks;
                        panel.triggers = trigs;
                        panel.table_ddl = ddl.clone();
                        panel.ddl_editor.update(cx, |ed, cx| {
                            ed.set_value(ddl, window, cx);
                        });
                    }
                    Err(e) => {
                        panel.meta_error = Some(e.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn cancel_table_data(&mut self, cx: &mut Context<Self>) {
        if let Some(cancel) = self.data_cancel.take() {
            cancel.cancel();
        }
        if self.loading_data {
            self.data_fetch_gen = self.data_fetch_gen.wrapping_add(1);
            self.loading_data = false;
            self.data_error = Some("Data fetch cancelled.".to_string());
            cx.notify();
        }
    }

    fn load_table_data(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(prev_cancel) = self.data_cancel.take() {
            prev_cancel.cancel();
        }

        self.data_fetch_gen = self.data_fetch_gen.wrapping_add(1);
        let gen_id = self.data_fetch_gen;
        let cancel = CancellationToken::new();
        self.data_cancel = Some(cancel.clone());
        self.loading_data = true;
        self.data_error = None;
        cx.notify();

        let target_ns = self.schema.as_deref().unwrap_or(&self.database);
        let qualified = self
            .engine
            .quote_qualified(Some(target_ns), &self.table);
        let base_sql = format!("SELECT * FROM {qualified}");
        // Apply SQL-level `LIMIT (DEFAULT_FETCH_LIMIT + 1)` on initial table fetch so
        // the server never streams an entire multi-million-row table over the wire.
        let query_sql = rewrite_query_for_grid(
            &base_sql,
            self.engine,
            None,
            None,
            Some(DEFAULT_FETCH_LIMIT.saturating_add(1)),
            None,
        );
        let target_db = self.database.clone();
        let app_state = self.app_state.clone();
        let conn_id = self.connection_id;

        let (_cancel, rx) = run_db_op(
            &app_state,
            conn_id,
            "Loading table data...",
            Some(target_db.clone()),
            RetryPolicy::ReconnectAndRetryOnce,
            Some(cancel),
            move |session, cancel| {
                let sql = query_sql.clone();
                let db = target_db.clone();
                async move {
                    session
                        .execute_query(
                            QueryRequest::new(sql)
                                .with_limit(DEFAULT_FETCH_LIMIT)
                                .with_database(db),
                            cancel,
                        )
                        .await
                }
            },
            cx,
        );

        cx.spawn_in(window, async move |this, cx| {
            let (res, _elapsed) = rx.await.unwrap_or_else(|_| {
                (
                    Err(rbeaver_core::CoreError::ConnectionFailed(
                        "Background table data fetch was aborted".to_string(),
                    )),
                    std::time::Duration::ZERO,
                )
            });
            let _ = this.update_in(cx, |panel, window, cx| {
                if panel.data_fetch_gen != gen_id {
                    return;
                }
                panel.loading_data = false;
                panel.data_cancel = None;
                match res {
                    Ok(batch) => {
                        let app_state = panel.app_state.clone();
                        let conn_id = Some(panel.connection_id);
                        let db = Some(panel.database.clone());
                        let grid = cx.new(|cx| {
                            DataGridView::new(
                                app_state,
                                conn_id,
                                db,
                                base_sql,
                                Arc::new(batch),
                                window,
                                cx,
                            )
                        });
                        panel.data_grid = Some(grid);
                    }
                    Err(e) => {
                        panel.data_error = Some(e.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_create_column_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_read_only(cx) {
            return;
        }
        let panel_entity = cx.entity().clone();
        let existing_col_names: Vec<String> = self
            .schema_buffer
            .effective_columns(&self.columns)
            .into_iter()
            .filter(|c| c.state != RowDiffState::Dropped)
            .map(|c| c.column.name)
            .collect();
        let engine = self.engine;

        ColumnEditorDialog::open(
            None,
            engine,
            existing_col_names,
            move |col, after, _window, cx| {
                panel_entity.update(cx, |panel, cx| {
                    panel.schema_buffer.stage_add_column(col, after);
                    cx.notify();
                });
            },
            window,
            cx,
        );
    }

    fn open_edit_column_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_read_only(cx) {
            return;
        }
        let eff = self.schema_buffer.effective_columns(&self.columns);
        let Some(ix) = self.selected_col_row else {
            return;
        };
        let Some(row) = eff.get(ix) else {
            return;
        };
        if row.state == RowDiffState::Dropped {
            return;
        }

        let old_name = row
            .original_name
            .clone()
            .unwrap_or_else(|| row.column.name.clone());
        let original_server_col = self
            .columns
            .iter()
            .find(|c| c.name == old_name)
            .cloned();
        let panel_entity = cx.entity().clone();
        let engine = self.engine;

        ColumnEditorDialog::open(
            Some(row.column.clone()),
            engine,
            Vec::new(),
            move |new_col, _after, _window, cx| {
                panel_entity.update(cx, |panel, cx| {
                    panel.schema_buffer.stage_modify_column(
                        old_name.clone(),
                        new_col,
                        original_server_col.as_ref(),
                    );
                    cx.notify();
                });
            },
            window,
            cx,
        );
    }

    fn drop_selected_column(&mut self, cx: &mut Context<Self>) {
        if self.is_read_only(cx) {
            return;
        }
        let eff = self.schema_buffer.effective_columns(&self.columns);
        let Some(ix) = self.selected_col_row else {
            return;
        };
        let Some(row) = eff.get(ix) else {
            return;
        };
        let target = row
            .original_name
            .as_deref()
            .unwrap_or(&row.column.name);
        self.schema_buffer.stage_drop_column(target);
        cx.notify();
    }

    fn open_create_index_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_read_only(cx) {
            return;
        }
        let col_names: Vec<String> = self
            .schema_buffer
            .effective_columns(&self.columns)
            .into_iter()
            .filter(|c| c.state != RowDiffState::Dropped)
            .map(|c| c.column.name)
            .collect();
        let table_name = self.table.clone();
        let engine = self.engine;
        let panel_entity = cx.entity().clone();

        CreateIndexDialog::open(
            table_name,
            engine,
            col_names,
            move |idx_info, _window, cx| {
                panel_entity.update(cx, |panel, cx| {
                    panel.schema_buffer.stage_add_index(idx_info);
                    cx.notify();
                });
            },
            window,
            cx,
        );
    }

    fn drop_selected_index(&mut self, cx: &mut Context<Self>) {
        if self.is_read_only(cx) {
            return;
        }
        let eff = self.schema_buffer.effective_indexes(&self.indexes);
        let Some(ix) = self.selected_idx_row else {
            return;
        };
        let Some(row) = eff.get(ix) else {
            return;
        };
        if row.index.is_primary {
            return;
        }
        self.schema_buffer.stage_drop_index(&row.index.name);
        cx.notify();
    }

    fn open_save_ddl_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.schema_buffer.is_dirty() || self.is_read_only(cx) {
            return;
        }
        let target_ns = self.schema.as_deref().unwrap_or(&self.database);
        let statements = match self.schema_buffer.generate_preview_sql(
            self.engine,
            Some(target_ns),
            &self.table,
        ) {
            Ok(s) if !s.is_empty() => s,
            Ok(_) => return,
            Err(err) => {
                self.meta_error = Some(err.to_string());
                cx.notify();
                return;
            }
        };

        let summary = self.schema_buffer.summary();
        let panel_entity = cx.entity().clone();
        let app_state = self.app_state.clone();
        let conn_id = self.connection_id;
        let db = self.database.clone();
        let tbl = self.table.clone();

        SqlPreviewDialogView::open_ddl(
            app_state.clone(),
            conn_id,
            Some(db.clone()),
            statements,
            summary,
            move |executed, elapsed_ms, window, cx| {
                app_state.update(cx, |s, cx| {
                    s.set_status(
                        format!(
                            "Applied {executed} DDL statement(s) to {db}.{tbl} ({elapsed_ms} ms)"
                        ),
                        cx,
                    );
                    s.notify_schema_metadata_changed(conn_id, db.clone(), tbl.clone(), cx);
                });
                panel_entity.update(cx, |panel, cx| {
                    panel.schema_buffer.clear();
                    panel.meta_error = None;
                    panel.load_metadata(window, cx);
                    // Also invalidate data grid if user had loaded it so schema changes reflect
                    if panel.data_grid.is_some() {
                        panel.data_grid = None;
                    }
                    cx.notify();
                });
            },
            window,
            cx,
        );
    }

    fn render_vertical_prop_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;

        v_flex()
            .w(px(174.0))
            .flex_shrink_0()
            .h_full()
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(border)
            .p(px(8.0))
            .gap(px(2.0))
            .children(PropertySubTab::ALL.into_iter().map(|tab| {
                let is_active = self.prop_tab == tab;
                let id_str = format!("tbld-prop-{}-{:?}", self.panel_id, tab);
                let count = match tab {
                    PropertySubTab::Columns if self.meta_loaded => Some(self.columns.len()),
                    PropertySubTab::Indexes if self.meta_loaded => Some(self.indexes.len()),
                    _ => None,
                };
                vertical_nav_item(
                    SharedString::from(id_str),
                    tab.icon(),
                    tab.label(),
                    count,
                    is_active,
                    theme,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.prop_tab = tab;
                    this.ddl_copied = false;
                    cx.notify();
                }))
            }))
    }

    fn render_columns_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let row_alt = theme.table_even;
        let sel_bg = theme.table_active;
        let ok = UiTokens::ok_green(theme);
        let warn = UiTokens::warn_amber(theme);
        let pk_gold = UiTokens::pk_gold(theme);
        let db_cyan = UiTokens::db_cyan(theme);
        let danger = UiTokens::danger_red(theme);
        let read_only = self.is_read_only(cx);

        let rows = self.schema_buffer.effective_columns(&self.columns);
        let has_sel = self
            .selected_col_row
            .and_then(|ix| rows.get(ix))
            .is_some();
        let sel_is_dropped = self
            .selected_col_row
            .and_then(|ix| rows.get(ix))
            .is_some_and(|r| r.state == RowDiffState::Dropped);

        v_flex()
            .size_full()
            .min_h_0()
            // Columns toolbar
            .child(
                h_flex()
                    .h(px(34.0))
                    .px(px(10.0))
                    .gap(px(6.0))
                    .items_center()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        Button::new("tbld-col-add")
                            .xsmall()
                            .primary()
                            .disabled(read_only)
                            .icon(Icon::new(LucideIcon::Plus).xsmall())
                            .label("Create Column")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_create_column_dialog(window, cx);
                            })),
                    )
                    .child(
                        Button::new("tbld-col-edit")
                            .xsmall()
                            .outline()
                            .disabled(read_only || !has_sel || sel_is_dropped)
                            .icon(Icon::new(LucideIcon::Pencil).xsmall())
                            .label("Edit Column")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_edit_column_dialog(window, cx);
                            })),
                    )
                    .child(
                        Button::new("tbld-col-drop")
                            .xsmall()
                            .outline()
                            .disabled(read_only || !has_sel)
                            .icon(Icon::new(LucideIcon::Trash).xsmall())
                            .label(if sel_is_dropped {
                                "Undo Drop"
                            } else {
                                "Drop Column"
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.drop_selected_column(cx);
                            })),
                    )
                    .child(
                        Label::new(format!("{} column(s)", rows.len()))
                            .ml_auto()
                            .text_xs()
                            .text_color(muted),
                    ),
            )
            // Table header
            .child(
                h_flex()
                    .h(px(28.0))
                    .px(px(10.0))
                    .gap(px(8.0))
                    .items_center()
                    .bg(row_alt)
                    .border_b_1()
                    .border_color(border)
                    .child(hdr_cell("", Some(px(22.0)), muted))
                    .child(hdr_cell("Column Name", Some(px(175.0)), muted))
                    .child(hdr_cell("Data Type", Some(px(130.0)), muted))
                    .child(hdr_cell("Length", Some(px(76.0)), muted))
                    .child(hdr_cell("Not Null", Some(px(62.0)), muted))
                    .child(hdr_cell("Default", Some(px(120.0)), muted))
                    .child(hdr_cell("Auto Inc", Some(px(64.0)), muted))
                    .child(hdr_cell("PK", Some(px(36.0)), muted))
                    .child(hdr_cell("Comment", None, muted)),
            )
            // Rows
            .child(
                v_flex()
                    .id(SharedString::from(format!("tbld-cols-{}", self.panel_id)))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(rows.into_iter().enumerate().map(|(ix, row)| {
                        let is_sel = self.selected_col_row == Some(ix);
                        let (base_type, len_str) = split_data_type_and_length(&row.column.data_type);
                        let (badge_txt, badge_color, row_tint) = match row.state {
                            RowDiffState::Unchanged => ("", muted, None),
                            RowDiffState::Added => ("+", ok, Some(ok.opacity(0.11))),
                            RowDiffState::Modified => ("~", warn, Some(warn.opacity(0.11))),
                            RowDiffState::Dropped => ("-", danger, Some(danger.opacity(0.13))),
                        };
                        let bg = if is_sel {
                            sel_bg
                        } else if let Some(t) = row_tint {
                            t
                        } else if ix % 2 == 1 {
                            row_alt.opacity(0.35)
                        } else {
                            transparent_black()
                        };
                        let name_color = if row.state == RowDiffState::Dropped {
                            danger
                        } else {
                            theme.foreground
                        };
                        let mut name_lbl = Label::new(row.column.name.clone())
                            .text_xs()
                            .font_medium()
                            .text_color(name_color)
                            .truncate();
                        if row.state == RowDiffState::Dropped {
                            name_lbl = name_lbl.line_through();
                        }

                        h_flex()
                            .id(SharedString::from(format!(
                                "tbld-col-row-{}-{ix}",
                                self.panel_id
                            )))
                            .h(px(26.0))
                            .px(px(10.0))
                            .gap(px(8.0))
                            .items_center()
                            .border_b_1()
                            .border_color(border.opacity(0.45))
                            .bg(bg)
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                                    this.selected_col_row = Some(ix);
                                    if ev.click_count >= 2 && !this.is_read_only(cx) {
                                        this.open_edit_column_dialog(window, cx);
                                    }
                                    cx.notify();
                                }),
                            )
                            .child(
                                div().w(px(22.0)).flex_shrink_0().child(
                                    Label::new(badge_txt)
                                        .text_xs()
                                        .font_bold()
                                        .text_color(badge_color),
                                ),
                            )
                            .child(
                                h_flex()
                                    .w(px(175.0))
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap(px(5.0))
                                    .overflow_hidden()
                                    .when(row.column.is_primary_key, |r| {
                                        r.child(
                                            Icon::new(LucideIcon::KeyRound)
                                                .xsmall()
                                                .text_color(pk_gold),
                                        )
                                    })
                                    .child(name_lbl),
                            )
                            .child(val_fixed(base_type, px(130.0), db_cyan))
                            .child(val_fixed(
                                if len_str.is_empty() { "—".into() } else { len_str },
                                px(76.0),
                                muted,
                            ))
                            .child(
                                div().w(px(62.0)).flex_shrink_0().overflow_hidden().when(
                                    !row.column.nullable,
                                    |d| d.child(badge_pill("NOT NULL", warn)),
                                ),
                            )
                            .child(
                                div().w(px(120.0)).flex_shrink_0().overflow_hidden().child(
                                    match row.column.default_value.as_deref() {
                                        Some(v) if v.eq_ignore_ascii_case("NULL") => {
                                            null_pill(theme).into_any_element()
                                        }
                                        Some(v) => Label::new(v.to_string())
                                            .text_xs()
                                            .text_color(muted)
                                            .truncate()
                                            .into_any_element(),
                                        None if row.column.nullable => {
                                            null_pill(theme).into_any_element()
                                        }
                                        None => Label::new("—")
                                            .text_xs()
                                            .text_color(UiTokens::muted_dim(theme))
                                            .into_any_element(),
                                    },
                                ),
                            )
                            .child(
                                div().w(px(64.0)).flex_shrink_0().overflow_hidden().when(
                                    row.column.is_auto_increment,
                                    |d| d.child(badge_pill("Yes", ok)),
                                ),
                            )
                            .child(
                                div().w(px(36.0)).flex_shrink_0().overflow_hidden().when(
                                    row.column.is_primary_key,
                                    |d| d.child(badge_pill_with_icon(LucideIcon::KeyRound, "PK", pk_gold)),
                                ),
                            )
                            .child(val_flex(
                                row.column.comment.as_deref().unwrap_or("").to_string(),
                                muted,
                            ))
                    })),
            )
            .into_any_element()
    }

    fn render_indexes_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let row_alt = theme.table_even;
        let sel_bg = theme.table_active;
        let ok = UiTokens::ok_green(theme);
        let warn = UiTokens::warn_amber(theme);
        let danger = UiTokens::danger_red(theme);
        let read_only = self.is_read_only(cx);

        let rows = self.schema_buffer.effective_indexes(&self.indexes);
        let selected_idx = self.selected_idx_row.and_then(|ix| rows.get(ix));
        let can_drop = selected_idx.is_some_and(|r| !r.index.is_primary);
        let sel_is_dropped = selected_idx.is_some_and(|r| r.state == RowDiffState::Dropped);

        v_flex()
            .size_full()
            .min_h_0()
            .child(
                h_flex()
                    .h(px(34.0))
                    .px(px(10.0))
                    .gap(px(6.0))
                    .items_center()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        Button::new("tbld-idx-add")
                            .xsmall()
                            .primary()
                            .disabled(read_only)
                            .icon(Icon::new(LucideIcon::Plus).xsmall())
                            .label("Create Index")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_create_index_dialog(window, cx);
                            })),
                    )
                    .child(
                        Button::new("tbld-idx-drop")
                            .xsmall()
                            .outline()
                            .disabled(read_only || !can_drop)
                            .icon(Icon::new(LucideIcon::Trash).xsmall())
                            .label(if sel_is_dropped {
                                "Undo Drop"
                            } else {
                                "Drop Index"
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.drop_selected_index(cx);
                            })),
                    )
                    .child(
                        Label::new(format!("{} index(es)", rows.len()))
                            .ml_auto()
                            .text_xs()
                            .text_color(muted),
                    ),
            )
            .child(
                h_flex()
                    .h(px(28.0))
                    .px(px(10.0))
                    .gap(px(8.0))
                    .items_center()
                    .bg(row_alt)
                    .border_b_1()
                    .border_color(border)
                    .child(hdr_cell("", Some(px(22.0)), muted))
                    .child(hdr_cell("Index Name", Some(px(210.0)), muted))
                    .child(hdr_cell("Columns", Some(px(240.0)), muted))
                    .child(hdr_cell("Unique", Some(px(68.0)), muted))
                    .child(hdr_cell("Type", Some(px(96.0)), muted))
                    .child(hdr_cell("Comment", None, muted)),
            )
            .child(
                v_flex()
                    .id(SharedString::from(format!("tbld-idxs-{}", self.panel_id)))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(rows.into_iter().enumerate().map(|(ix, row)| {
                        let is_sel = self.selected_idx_row == Some(ix);
                        let (badge_txt, badge_color, row_tint) = match row.state {
                            RowDiffState::Unchanged | RowDiffState::Modified => ("", muted, None),
                            RowDiffState::Added => ("+", ok, Some(ok.opacity(0.11))),
                            RowDiffState::Dropped => ("-", danger, Some(danger.opacity(0.13))),
                        };
                        let bg = if is_sel {
                            sel_bg
                        } else if let Some(t) = row_tint {
                            t
                        } else if ix % 2 == 1 {
                            row_alt.opacity(0.35)
                        } else {
                            transparent_black()
                        };
                        let mut name_lbl = Label::new(row.index.name.clone())
                            .text_xs()
                            .font_medium()
                            .text_color(if row.state == RowDiffState::Dropped {
                                danger
                            } else {
                                theme.foreground
                            })
                            .truncate();
                        if row.state == RowDiffState::Dropped {
                            name_lbl = name_lbl.line_through();
                        }

                        h_flex()
                            .id(SharedString::from(format!(
                                "tbld-idx-row-{}-{ix}",
                                self.panel_id
                            )))
                            .h(px(26.0))
                            .px(px(10.0))
                            .gap(px(8.0))
                            .items_center()
                            .border_b_1()
                            .border_color(border.opacity(0.45))
                            .bg(bg)
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.selected_idx_row = Some(ix);
                                    cx.notify();
                                }),
                            )
                            .child(
                                div().w(px(22.0)).flex_shrink_0().child(
                                    Label::new(badge_txt)
                                        .text_xs()
                                        .font_bold()
                                        .text_color(badge_color),
                                ),
                            )
                            .child(
                                h_flex()
                                    .w(px(210.0))
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap(px(5.0))
                                    .overflow_hidden()
                                    .when(row.index.is_primary, |r| {
                                        r.child(
                                            Icon::new(LucideIcon::KeyRound)
                                                .xsmall()
                                                .text_color(UiTokens::pk_gold(theme)),
                                        )
                                    })
                                    .child(name_lbl),
                            )
                            .child(val_fixed(row.index.columns.join(", "), px(240.0), muted))
                            .child(
                                div().w(px(68.0)).flex_shrink_0().overflow_hidden().child(
                                    if row.index.is_primary {
                                        badge_pill("PRIMARY", UiTokens::pk_gold(theme)).into_any_element()
                                    } else if row.index.is_unique {
                                        badge_pill("UNIQUE", warn).into_any_element()
                                    } else {
                                        Label::new("No")
                                            .text_xs()
                                            .text_color(muted)
                                            .into_any_element()
                                    },
                                ),
                            )
                            .child(val_fixed(
                                row.index.index_type.as_deref().unwrap_or("BTREE").to_string(),
                                px(96.0),
                                muted,
                            ))
                            .child(val_flex(
                                row.index.comment.as_deref().unwrap_or("").to_string(),
                                muted,
                            ))
                    })),
            )
            .into_any_element()
    }

    fn render_constraints_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let row_alt = theme.table_even;

        let pk_and_unique: Vec<&IndexInfo> = self
            .indexes
            .iter()
            .filter(|i| i.is_primary || i.is_unique)
            .collect();

        v_flex()
            .id(SharedString::from(format!("tbld-cons-{}", self.panel_id)))
            .size_full()
            .min_h_0()
            .overflow_y_scroll()
            .p(px(12.0))
            .gap(px(16.0))
            // Section 1: Primary & Unique Keys
            .child(
                v_flex()
                    .gap(px(6.0))
                    .child(Label::new("Primary & Unique Constraints").text_xs().font_semibold())
                    .child(if pk_and_unique.is_empty() {
                        Label::new("None").text_xs().text_color(muted).into_any_element()
                    } else {
                        v_flex()
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(border)
                            .overflow_hidden()
                            .child(
                                h_flex()
                                    .h(px(26.0))
                                    .px(px(10.0))
                                    .gap(px(8.0))
                                    .items_center()
                                    .bg(row_alt)
                                    .border_b_1()
                                    .border_color(border)
                                    .child(hdr_cell("Name", Some(px(200.0)), muted))
                                    .child(hdr_cell("Type", Some(px(110.0)), muted))
                                    .child(hdr_cell("Columns", None, muted)),
                            )
                            .children(pk_and_unique.into_iter().map(|idx| {
                                h_flex()
                                    .h(px(25.0))
                                    .px(px(10.0))
                                    .gap(px(8.0))
                                    .items_center()
                                    .border_b_1()
                                    .border_color(border.opacity(0.4))
                                    .child(val_fixed(idx.name.clone(), px(200.0), theme.foreground))
                                    .child(
                                        div().w(px(110.0)).flex_shrink_0().overflow_hidden().child(
                                            if idx.is_primary {
                                                badge_pill_with_icon(
                                                    LucideIcon::KeyRound,
                                                    "PRIMARY KEY",
                                                    UiTokens::pk_gold(theme),
                                                )
                                            } else {
                                                badge_pill("UNIQUE", UiTokens::warn_amber(theme))
                                            },
                                        ),
                                    )
                                    .child(val_flex(idx.columns.join(", "), muted))
                            }))
                            .into_any_element()
                    }),
            )
            // Section 2: Foreign Keys
            .child(
                v_flex()
                    .gap(px(6.0))
                    .child(Label::new("Foreign Keys").text_xs().font_semibold())
                    .child(if self.foreign_keys.is_empty() {
                        Label::new("No foreign keys defined on this table.")
                            .text_xs()
                            .text_color(muted)
                            .into_any_element()
                    } else {
                        v_flex()
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(border)
                            .overflow_hidden()
                            .child(
                                h_flex()
                                    .h(px(26.0))
                                    .px(px(10.0))
                                    .gap(px(8.0))
                                    .items_center()
                                    .bg(row_alt)
                                    .border_b_1()
                                    .border_color(border)
                                    .child(hdr_cell("Constraint", Some(px(170.0)), muted))
                                    .child(hdr_cell("Columns", Some(px(130.0)), muted))
                                    .child(hdr_cell("References", Some(px(200.0)), muted))
                                    .child(hdr_cell("ON UPDATE", Some(px(95.0)), muted))
                                    .child(hdr_cell("ON DELETE", None, muted)),
                            )
                            .children(self.foreign_keys.iter().map(|fk| {
                                let ref_tbl = match &fk.referenced_schema {
                                    Some(s) if !s.is_empty() => format!("{s}.{}", fk.referenced_table),
                                    _ => fk.referenced_table.clone(),
                                };
                                let ref_full = format!(
                                    "{ref_tbl} ({})",
                                    fk.referenced_columns.join(", ")
                                );
                                h_flex()
                                    .h(px(25.0))
                                    .px(px(10.0))
                                    .gap(px(8.0))
                                    .items_center()
                                    .border_b_1()
                                    .border_color(border.opacity(0.4))
                                    .child(val_fixed(fk.name.clone(), px(170.0), theme.foreground))
                                    .child(val_fixed(fk.columns.join(", "), px(130.0), muted))
                                    .child(val_fixed(ref_full, px(200.0), muted))
                                    .child(val_fixed(
                                        fk.on_update.as_deref().unwrap_or("—").to_string(),
                                        px(95.0),
                                        muted,
                                    ))
                                    .child(val_flex(
                                        fk.on_delete.as_deref().unwrap_or("—").to_string(),
                                        muted,
                                    ))
                            }))
                            .into_any_element()
                    }),
            )
            // Section 3: Check Constraints
            .child(
                v_flex()
                    .gap(px(6.0))
                    .child(Label::new("Check Constraints").text_xs().font_semibold())
                    .child(if self.check_constraints.is_empty() {
                        Label::new("No check constraints defined on this table.")
                            .text_xs()
                            .text_color(muted)
                            .into_any_element()
                    } else {
                        v_flex()
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(border)
                            .overflow_hidden()
                            .child(
                                h_flex()
                                    .h(px(26.0))
                                    .px(px(10.0))
                                    .gap(px(8.0))
                                    .items_center()
                                    .bg(row_alt)
                                    .border_b_1()
                                    .border_color(border)
                                    .child(hdr_cell("Constraint", Some(px(200.0)), muted))
                                    .child(hdr_cell("Expression", None, muted)),
                            )
                            .children(self.check_constraints.iter().map(|chk| {
                                h_flex()
                                    .h(px(25.0))
                                    .px(px(10.0))
                                    .gap(px(8.0))
                                    .items_center()
                                    .border_b_1()
                                    .border_color(border.opacity(0.4))
                                    .child(val_fixed(chk.name.clone(), px(200.0), theme.foreground))
                                    .child(val_flex(chk.expression.clone(), muted))
                            }))
                            .into_any_element()
                    }),
            )
            .into_any_element()
    }

    fn render_triggers_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let row_alt = theme.table_even;
        let sel_bg = theme.table_active;

        if self.triggers.is_empty() {
            return h_flex()
                .size_full()
                .items_center()
                .justify_center()
                .child(
                    Label::new("No triggers defined on this table.")
                        .text_sm()
                        .text_color(muted),
                )
                .into_any_element();
        }

        let selected_def = self
            .selected_trigger_row
            .and_then(|ix| self.triggers.get(ix))
            .and_then(|t| t.definition.clone());

        v_flex()
            .size_full()
            .min_h_0()
            .child(
                h_flex()
                    .h(px(28.0))
                    .px(px(10.0))
                    .gap(px(8.0))
                    .items_center()
                    .bg(row_alt)
                    .border_b_1()
                    .border_color(border)
                    .child(hdr_cell("Trigger Name", Some(px(220.0)), muted))
                    .child(hdr_cell("Timing", Some(px(96.0)), muted))
                    .child(hdr_cell("Event", None, muted)),
            )
            .child(
                v_flex()
                    .id(SharedString::from(format!("tbld-trigs-{}", self.panel_id)))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(self.triggers.iter().enumerate().map(|(ix, t)| {
                        let is_sel = self.selected_trigger_row == Some(ix);
                        h_flex()
                            .h(px(26.0))
                            .px(px(10.0))
                            .gap(px(8.0))
                            .items_center()
                            .border_b_1()
                            .border_color(border.opacity(0.45))
                            .bg(if is_sel { sel_bg } else { transparent_black() })
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.selected_trigger_row = Some(ix);
                                    cx.notify();
                                }),
                            )
                            .child(val_fixed(t.name.clone(), px(220.0), theme.foreground))
                            .child(val_fixed(t.timing.clone(), px(96.0), muted))
                            .child(val_flex(t.event.clone(), muted))
                    })),
            )
            .children(selected_def.map(|def| {
                v_flex()
                    .h(px(140.0))
                    .flex_shrink_0()
                    .border_t_1()
                    .border_color(border)
                    .bg(row_alt)
                    .p(px(8.0))
                    .gap(px(4.0))
                    .child(
                        Label::new("Trigger Definition")
                            .text_xs()
                            .font_semibold()
                            .text_color(muted),
                    )
                    .child(div().flex_1().min_h_0().overflow_hidden().child(Label::new(def).text_xs()))
            }))
            .into_any_element()
    }

    fn render_ddl_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let border = cx.theme().border;
        v_flex()
            .size_full()
            .p(px(10.0))
            .gap(px(8.0))
            .child(
                h_flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        Button::new("tbld-copy-ddl")
                            .xsmall()
                            .outline()
                            .icon(Icon::new(LucideIcon::Copy).xsmall())
                            .label(if self.ddl_copied { "Copied!" } else { "Copy DDL" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    this.table_ddl.clone(),
                                ));
                                this.ddl_copied = true;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(border)
                    .overflow_hidden()
                    .child(Editor::new(&self.ddl_editor).bordered(false).h_full()),
            )
            .into_any_element()
    }

    fn render_dirty_footer(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.schema_buffer.is_dirty() {
            return None;
        }
        let theme = cx.theme();
        let border = theme.border;
        let ok = UiTokens::ok_green(theme);
        let warn = UiTokens::warn_amber(theme);
        let danger = UiTokens::danger_red(theme);
        let s = self.schema_buffer.summary();

        let mut badges: Vec<AnyElement> = Vec::new();
        if s.added_columns > 0 {
            badges.push(diff_badge(format!("+{} col", s.added_columns), ok));
        }
        if s.modified_columns > 0 {
            badges.push(diff_badge(format!("~{} col", s.modified_columns), warn));
        }
        if s.dropped_columns > 0 {
            badges.push(diff_badge(format!("-{} col", s.dropped_columns), danger));
        }
        if s.added_indexes > 0 {
            badges.push(diff_badge(format!("+{} idx", s.added_indexes), ok));
        }
        if s.dropped_indexes > 0 {
            badges.push(diff_badge(format!("-{} idx", s.dropped_indexes), danger));
        }

        Some(
            h_flex()
                .h(px(38.0))
                .flex_shrink_0()
                .px(px(12.0))
                .gap(px(8.0))
                .items_center()
                .border_t_1()
                .border_color(border)
                .bg(theme.sidebar)
                .child(Icon::new(LucideIcon::TriangleAlert).small().text_color(warn))
                .child(
                    Label::new(format!("{} pending schema change(s):", s.total_ops()))
                        .text_xs()
                        .font_semibold(),
                )
                .children(badges)
                .child(
                    h_flex()
                        .ml_auto()
                        .gap(px(8.0))
                        .child(
                            Button::new("tbld-ddl-cancel")
                                .xsmall()
                                .ghost()
                                .label("Cancel")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.schema_buffer.clear();
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("tbld-ddl-save")
                                .xsmall()
                                .primary()
                                .icon(Icon::new(LucideIcon::Save).xsmall())
                                .label(format!("Save ({})", s.total_ops()))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_save_ddl_preview(window, cx);
                                })),
                        ),
                )
                .into_any_element(),
        )
    }
}

impl Render for TableDesignerPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let bg = theme.background;
        let sidebar_bg = theme.sidebar;
        let border = theme.border;
        let muted = theme.muted_foreground;
        let danger = UiTokens::danger_red(theme);
        let read_only = self.is_read_only(cx);

        let table_size_label: Option<SharedString> = self
            .app_state
            .read(cx)
            .catalog_cache
            .read()
            .ok()
            .and_then(|cache| {
                cache
                    .get(self.connection_id)
                    .and_then(|cc| cc.tables(self.schema.as_deref().unwrap_or(&self.database)))
                    .and_then(|tables| tables.iter().find(|t| t.name == self.table))
                    .and_then(|t| {
                        if t.data_length.is_some() || t.index_length.is_some() {
                            let total = t
                                .data_length
                                .unwrap_or(0)
                                .saturating_add(t.index_length.unwrap_or(0));
                            Some(format_compact_size(total).into())
                        } else {
                            None
                        }
                    })
            });

        let top_bar = h_flex()
            .h(px(38.0))
            .flex_shrink_0()
            .px(px(12.0))
            .gap(px(10.0))
            .items_center()
            .border_b_1()
            .border_color(border)
            .bg(sidebar_bg)
            .child(
                segmented_tab_group(theme)
                    .child(
                        segmented_tab(
                            "tbld-top-data",
                            LucideIcon::Table2,
                            "Data",
                            self.top_tab == TableTopTab::Data,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.top_tab = TableTopTab::Data;
                            if this.data_grid.is_none() && !this.loading_data {
                                this.load_table_data(window, cx);
                            }
                            cx.notify();
                        })),
                    )
                    .child(
                        segmented_tab(
                            "tbld-top-props",
                            LucideIcon::SlidersHorizontal,
                            "Properties",
                            self.top_tab == TableTopTab::Properties,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.top_tab = TableTopTab::Properties;
                            if !this.meta_loaded && !this.loading_meta {
                                this.load_metadata(window, cx);
                            }
                            cx.notify();
                        })),
                    ),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap(px(5.0))
                    .child(
                        Icon::new(LucideIcon::Database)
                            .xsmall()
                            .text_color(UiTokens::db_cyan(theme)),
                    )
                    .child(
                        Label::new(format!(
                            "{} /",
                            match &self.schema {
                                Some(s) => format!("{}.{s}", self.database),
                                None => self.database.clone(),
                            }
                        ))
                            .text_xs()
                            .text_color(muted),
                    )
                    .child(
                        Label::new(self.table.clone())
                            .text_xs()
                            .font_semibold()
                            .text_color(theme.foreground),
                    )
                    .children(table_size_label.map(|sz| {
                        Label::new(sz)
                            .ml(px(4.0))
                            .text_xs()
                            .text_color(UiTokens::muted_dim(theme))
                    })),
            )
            .child(
                h_flex()
                    .ml_auto()
                    .items_center()
                    .gap(px(6.0))
                    .when(read_only, |r| {
                        r.child(badge_pill_with_icon(
                            LucideIcon::Lock,
                            "Read-Only",
                            UiTokens::muted_dim(theme),
                        ))
                    })
                    .child(
                        Button::new("tbld-refresh")
                            .xsmall()
                            .outline()
                            .icon(Icon::new(LucideIcon::RefreshCw).xsmall())
                            .label("Refresh")
                            .on_click(cx.listener(|this, _, window, cx| match this.top_tab {
                                TableTopTab::Properties => this.load_metadata(window, cx),
                                TableTopTab::Data => this.load_table_data(window, cx),
                            })),
                    ),
            );

        let main_body: AnyElement = match self.top_tab {
            TableTopTab::Properties => {
                let right_pane: AnyElement = if self.loading_meta {
                    h_flex()
                        .size_full()
                        .items_center()
                        .justify_center()
                        .gap(px(8.0))
                        .child(Spinner::new().small())
                        .child(
                            Label::new("Loading table metadata...")
                                .text_sm()
                                .text_color(muted),
                        )
                        .into_any_element()
                } else if let Some(err) = &self.meta_error {
                    h_flex()
                        .size_full()
                        .items_center()
                        .justify_center()
                        .gap(px(8.0))
                        .p(px(16.0))
                        .child(Icon::new(LucideIcon::CircleAlert).small().text_color(danger))
                        .child(Label::new(err.clone()).text_sm().text_color(danger))
                        .into_any_element()
                } else {
                    match self.prop_tab {
                        PropertySubTab::Columns => self.render_columns_tab(cx),
                        PropertySubTab::Indexes => self.render_indexes_tab(cx),
                        PropertySubTab::Constraints => self.render_constraints_tab(cx),
                        PropertySubTab::Triggers => self.render_triggers_tab(cx),
                        PropertySubTab::Ddl => self.render_ddl_tab(cx),
                    }
                };

                v_flex()
                    .size_full()
                    .min_h_0()
                    .child(
                        h_flex()
                            .flex_1()
                            .min_h_0()
                            .size_full()
                            .child(self.render_vertical_prop_tabs(cx))
                            .child(div().flex_1().min_w_0().h_full().child(right_pane)),
                    )
                    .children(self.render_dirty_footer(cx))
                    .into_any_element()
            }
            TableTopTab::Data => {
                if self.loading_data {
                    h_flex()
                        .size_full()
                        .items_center()
                        .justify_center()
                        .gap(px(10.0))
                        .child(Spinner::new().small())
                        .child(Label::new("Fetching table rows...").text_sm().text_color(muted))
                        .child(
                            Button::new("tbld-cancel-data")
                                .xsmall()
                                .ghost()
                                .icon(Icon::new(LucideIcon::X).xsmall())
                                .label("Cancel")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.cancel_table_data(cx);
                                })),
                        )
                        .into_any_element()
                } else if let Some(err) = &self.data_error {
                    h_flex()
                        .size_full()
                        .items_center()
                        .justify_center()
                        .gap(px(8.0))
                        .p(px(16.0))
                        .child(Icon::new(LucideIcon::CircleAlert).small().text_color(danger))
                        .child(Label::new(err.clone()).text_sm().text_color(danger))
                        .into_any_element()
                } else if let Some(grid) = &self.data_grid {
                    div().size_full().child(grid.clone()).into_any_element()
                } else {
                    h_flex()
                        .size_full()
                        .items_center()
                        .justify_center()
                        .child(Label::new("Click Refresh to load table data.").text_sm().text_color(muted))
                        .into_any_element()
                }
            }
        };

        v_flex()
            .size_full()
            .bg(bg)
            .child(top_bar)
            .child(div().flex_1().min_h_0().size_full().child(main_body))
    }
}

// ---------------------------------------------------------------------------
// Create / Edit Column Modal
// ---------------------------------------------------------------------------

type OnColumnSaved = Arc<dyn Fn(ColumnDefinition, Option<String>, &mut Window, &mut App) + Send + Sync>;

struct ColumnEditorDialog {
    is_edit: bool,
    engine: EngineKind,
    existing_cols: Vec<String>,
    name_input: Entity<InputState>,
    type_input: Entity<InputState>,
    length_input: Entity<InputState>,
    default_input: Entity<InputState>,
    comment_input: Entity<InputState>,
    after_input: Entity<InputState>,
    not_null: bool,
    auto_increment: bool,
    is_primary_key: bool,
    ordinal_position: u32,
    validation_error: Option<String>,
    on_saved: OnColumnSaved,
}

impl ColumnEditorDialog {
    fn open(
        existing: Option<ColumnDefinition>,
        engine: EngineKind,
        existing_cols: Vec<String>,
        on_saved: impl Fn(ColumnDefinition, Option<String>, &mut Window, &mut App) + Send + Sync + 'static,
        window: &mut Window,
        cx: &mut App,
    ) {
        let is_edit = existing.is_some();
        let title = if is_edit {
            "Edit Column"
        } else {
            "Create Column"
        };
        let on_saved: OnColumnSaved = Arc::new(on_saved);
        let view = cx.new(|cx| {
            let (init_name, init_type, init_len, init_def, init_comment, not_null, auto_inc, pk, ord) =
                match existing {
                    Some(c) => {
                        let (bt, len) = split_data_type_and_length(&c.data_type);
                        (
                            c.name,
                            bt,
                            len,
                            c.default_value.unwrap_or_default(),
                            c.comment.unwrap_or_default(),
                            !c.nullable,
                            c.is_auto_increment,
                            c.is_primary_key,
                            c.ordinal_position,
                        )
                    }
                    None => (
                        String::new(),
                        "varchar".to_string(),
                        "255".to_string(),
                        String::new(),
                        String::new(),
                        false,
                        false,
                        false,
                        0,
                    ),
                };

            let name_input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("e.g. status_code")
                    .default_value(init_name)
            });
            let type_input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("varchar, int, bigint, text, timestamp...")
                    .default_value(init_type)
            });
            let length_input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("e.g. 255 or 10,2")
                    .default_value(init_len)
            });
            let default_input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Optional SQL default (e.g. 0, 'active', CURRENT_TIMESTAMP)")
                    .default_value(init_def)
            });
            let comment_input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Optional column comment")
                    .default_value(init_comment)
            });
            let after_input = cx.new(|cx| {
                InputState::new(window, cx).placeholder("Optional column name (MySQL AFTER)")
            });

            Self {
                is_edit,
                engine,
                existing_cols,
                name_input,
                type_input,
                length_input,
                default_input,
                comment_input,
                after_input,
                not_null,
                auto_increment: auto_inc,
                is_primary_key: pk,
                ordinal_position: ord,
                validation_error: None,
                on_saved,
            }
        });

        window.open_dialog(cx, move |dialog: Dialog, _window, _cx| {
            dialog
                .title(title)
                .w(px(520.0))
                .overlay(true)
                .overlay_closable(false)
                .child(view.clone())
        });
    }

    fn apply_type_preset(&mut self, base: &str, default_len: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.type_input.update(cx, |inp, cx| {
            inp.set_value(base.to_string(), window, cx);
        });
        self.length_input.update(cx, |inp, cx| {
            inp.set_value(default_len.to_string(), window, cx);
        });
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.name_input.read(cx).value().trim().to_string();
        let base_type = self.type_input.read(cx).value().trim().to_string();
        let length = self.length_input.read(cx).value().trim().to_string();
        let default_raw = self.default_input.read(cx).value().trim().to_string();
        let comment_raw = self.comment_input.read(cx).value().trim().to_string();
        let after_raw = self.after_input.read(cx).value().trim().to_string();

        if name.is_empty() {
            self.validation_error = Some("Column name is required.".to_string());
            cx.notify();
            return;
        }
        if base_type.is_empty() {
            self.validation_error = Some("Data type is required.".to_string());
            cx.notify();
            return;
        }

        let data_type = combine_data_type_and_length(&base_type, &length);
        let col = ColumnDefinition {
            name,
            data_type,
            nullable: !self.not_null,
            default_value: (!default_raw.is_empty()).then_some(default_raw),
            is_primary_key: self.is_primary_key,
            is_auto_increment: self.auto_increment,
            extra: None,
            comment: (!comment_raw.is_empty()).then_some(comment_raw),
            ordinal_position: self.ordinal_position,
        };
        let after = (!after_raw.is_empty()).then_some(after_raw);
        let cb = self.on_saved.clone();
        cb(col, after, window, cx);
        window.close_dialog(cx);
    }
}

impl Render for ColumnEditorDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let danger = UiTokens::danger_red(theme);
        let show_after = !self.is_edit && matches!(self.engine, EngineKind::MySql | EngineKind::MariaDb);

        let presets: &[(&str, &str)] = &[
            ("varchar", "255"),
            ("int", ""),
            ("bigint", ""),
            ("text", ""),
            ("boolean", ""),
            ("decimal", "10,2"),
            ("timestamp", ""),
            ("json", ""),
        ];

        v_flex()
            .w_full()
            .gap(px(10.0))
            .pt(px(4.0))
            .child(form_field("Column Name *", Input::new(&self.name_input).small()))
            .child(
                h_flex()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .child(form_field("Data Type *", Input::new(&self.type_input).small())),
                    )
                    .child(
                        div()
                            .w(px(140.0))
                            .child(form_field("Length / Precision", Input::new(&self.length_input).small())),
                    ),
            )
            // Quick type presets
            .child(
                h_flex()
                    .flex_wrap()
                    .gap(px(4.0))
                    .children(presets.iter().map(|(ty, len)| {
                        let ty_s = (*ty).to_string();
                        let len_s = (*len).to_string();
                        Button::new(SharedString::from(format!("col-preset-{ty}")))
                            .xsmall()
                            .ghost()
                            .label(*ty)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.apply_type_preset(&ty_s, &len_s, window, cx);
                            }))
                    })),
            )
            .child(
                h_flex()
                    .gap(px(18.0))
                    .items_center()
                    .child(
                        Checkbox::new("col-not-null")
                            .label("Not Null")
                            .checked(self.not_null)
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.not_null = *checked;
                                cx.notify();
                            })),
                    )
                    .child(
                        Checkbox::new("col-auto-inc")
                            .label(match self.engine {
                                EngineKind::PostgreSql => "Identity / Serial",
                                _ => "Auto Increment",
                            })
                            .checked(self.auto_increment)
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.auto_increment = *checked;
                                cx.notify();
                            })),
                    ),
            )
            .child(form_field("Default Value", Input::new(&self.default_input).small()))
            .child(form_field("Comment", Input::new(&self.comment_input).small()))
            .when(show_after, |v| {
                let hint = if self.existing_cols.is_empty() {
                    "After Column (optional)".to_string()
                } else {
                    format!(
                        "After Column (optional, e.g. {})",
                        self.existing_cols.last().cloned().unwrap_or_default()
                    )
                };
                v.child(form_field(hint, Input::new(&self.after_input).small()))
            })
            .children(self.validation_error.as_ref().map(|err| {
                Label::new(err.clone()).text_xs().text_color(danger)
            }))
            .child(
                h_flex()
                    .pt(px(8.0))
                    .border_t_1()
                    .border_color(border)
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        Label::new("Stages an ALTER TABLE change (previewed before persisting)")
                            .mr_auto()
                            .text_xs()
                            .text_color(muted),
                    )
                    .child(
                        Button::new("col-dlg-cancel")
                            .small()
                            .ghost()
                            .label("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("col-dlg-ok")
                            .small()
                            .primary()
                            .icon(Icon::new(LucideIcon::Check).xsmall())
                            .label(if self.is_edit { "Stage Edit" } else { "Stage Add" })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.submit(window, cx);
                            })),
                    ),
            )
    }
}

// ---------------------------------------------------------------------------
// Create Index Modal
// ---------------------------------------------------------------------------

type OnIndexSaved = Arc<dyn Fn(IndexInfo, &mut Window, &mut App) + Send + Sync>;

struct CreateIndexDialog {
    table_name: String,
    engine: EngineKind,
    available_columns: Vec<String>,
    /// Selected `(column_name, is_desc)` pairs in index order.
    selected_columns: Vec<(String, bool)>,
    name_input: Entity<InputState>,
    comment_input: Entity<InputState>,
    is_unique: bool,
    index_type: String,
    validation_error: Option<String>,
    on_saved: OnIndexSaved,
}

impl CreateIndexDialog {
    fn open(
        table_name: String,
        engine: EngineKind,
        available_columns: Vec<String>,
        on_saved: impl Fn(IndexInfo, &mut Window, &mut App) + Send + Sync + 'static,
        window: &mut Window,
        cx: &mut App,
    ) {
        let on_saved: OnIndexSaved = Arc::new(on_saved);
        let view = cx.new(|cx| {
            let suggested_name = available_columns
                .first()
                .map(|c| format!("idx_{table_name}_{c}"))
                .unwrap_or_else(|| format!("idx_{table_name}_1"));
            let initial_sel = available_columns
                .first()
                .map(|c| vec![(c.clone(), false)])
                .unwrap_or_default();

            let name_input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("e.g. idx_users_email")
                    .default_value(suggested_name)
            });
            let comment_input = cx.new(|cx| {
                InputState::new(window, cx).placeholder("Optional index comment")
            });

            Self {
                table_name,
                engine,
                available_columns,
                selected_columns: initial_sel,
                name_input,
                comment_input,
                is_unique: false,
                index_type: "BTREE".to_string(),
                validation_error: None,
                on_saved,
            }
        });

        window.open_dialog(cx, move |dialog: Dialog, _window, _cx| {
            dialog
                .title("Create Index")
                .w(px(540.0))
                .overlay(true)
                .overlay_closable(false)
                .child(view.clone())
        });
    }

    fn toggle_column(&mut self, col: String, cx: &mut Context<Self>) {
        if let Some(pos) = self.selected_columns.iter().position(|(c, _)| c == &col) {
            self.selected_columns.remove(pos);
        } else {
            self.selected_columns.push((col, false));
        }
        cx.notify();
    }

    fn toggle_order(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(entry) = self.selected_columns.get_mut(ix) {
            entry.1 = !entry.1;
            cx.notify();
        }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.name_input.read(cx).value().trim().to_string();
        let comment_raw = self.comment_input.read(cx).value().trim().to_string();

        if name.is_empty() {
            self.validation_error = Some("Index name is required.".to_string());
            cx.notify();
            return;
        }
        if self.selected_columns.is_empty() {
            self.validation_error = Some("Select at least one column for the index.".to_string());
            cx.notify();
            return;
        }

        let columns: Vec<String> = self
            .selected_columns
            .iter()
            .map(|(col, is_desc)| {
                if *is_desc {
                    format!("{col} DESC")
                } else {
                    format!("{col} ASC")
                }
            })
            .collect();

        let idx = IndexInfo {
            name,
            table_name: self.table_name.clone(),
            columns,
            is_unique: self.is_unique,
            is_primary: false,
            index_type: Some(self.index_type.clone()),
            comment: (!comment_raw.is_empty()).then_some(comment_raw),
        };
        let cb = self.on_saved.clone();
        cb(idx, window, cx);
        window.close_dialog(cx);
    }
}

impl Render for CreateIndexDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let accent = theme.accent;
        let danger = UiTokens::danger_red(theme);

        let index_types: &[&str] = match self.engine {
            EngineKind::PostgreSql => &["BTREE", "HASH", "GIN", "GIST"],
            EngineKind::MySql | EngineKind::MariaDb => &["BTREE", "HASH", "FULLTEXT"],
        };

        v_flex()
            .w_full()
            .gap(px(10.0))
            .pt(px(4.0))
            .child(form_field("Index Name *", Input::new(&self.name_input).small()))
            // Unique + Index Type selector
            .child(
                h_flex()
                    .items_center()
                    .gap(px(12.0))
                    .child(
                        Checkbox::new("idx-unique")
                            .label("Unique Index")
                            .checked(self.is_unique)
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.is_unique = *checked;
                                cx.notify();
                            })),
                    )
                    .child(
                        h_flex()
                            .ml_auto()
                            .items_center()
                            .gap(px(4.0))
                            .child(Label::new("Type:").text_xs().text_color(muted))
                            .children(index_types.iter().map(|ty| {
                                let is_cur = self.index_type.eq_ignore_ascii_case(ty);
                                let ty_s = (*ty).to_string();
                                Button::new(SharedString::from(format!("idx-type-{ty}")))
                                    .xsmall()
                                    .when(is_cur, |b| b.primary())
                                    .when(!is_cur, |b| b.outline())
                                    .label(*ty)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.index_type = ty_s.clone();
                                        cx.notify();
                                    }))
                            })),
                    ),
            )
            // Multi-column picker
            .child(
                v_flex()
                    .gap(px(4.0))
                    .child(
                        Label::new("Select Columns (click to add/remove):")
                            .text_xs()
                            .font_medium(),
                    )
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap(px(4.0))
                            .p(px(6.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(border)
                            .bg(theme.sidebar)
                            .children(self.available_columns.iter().map(|col| {
                                let is_picked =
                                    self.selected_columns.iter().any(|(c, _)| c == col);
                                let col_c = col.clone();
                                Button::new(SharedString::from(format!("idx-pick-{col}")))
                                    .xsmall()
                                    .when(is_picked, |b| b.primary())
                                    .when(!is_picked, |b| b.outline())
                                    .label(col.clone())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.toggle_column(col_c.clone(), cx);
                                    }))
                            })),
                    ),
            )
            // Selected columns + ASC/DESC toggle
            .when(!self.selected_columns.is_empty(), |v| {
                v.child(
                    v_flex()
                        .gap(px(4.0))
                        .child(
                            Label::new("Index Key Order (click ASC/DESC to toggle):")
                                .text_xs()
                                .text_color(muted),
                        )
                        .child(
                            h_flex()
                                .flex_wrap()
                                .gap(px(6.0))
                                .children(self.selected_columns.iter().enumerate().map(
                                    |(ix, (col, is_desc))| {
                                        let dir = if *is_desc { "DESC" } else { "ASC" };
                                        h_flex()
                                            .items_center()
                                            .gap(px(4.0))
                                            .px(px(7.0))
                                            .py(px(3.0))
                                            .rounded(px(4.0))
                                            .border_1()
                                            .border_color(accent.opacity(0.6))
                                            .bg(accent.opacity(0.14))
                                            .child(
                                                Label::new(format!("{}. {col}", ix + 1))
                                                    .text_xs()
                                                    .font_medium(),
                                            )
                                            .child(
                                                Button::new(SharedString::from(format!(
                                                    "idx-dir-{ix}"
                                                )))
                                                .xsmall()
                                                .ghost()
                                                .label(dir)
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.toggle_order(ix, cx);
                                                })),
                                            )
                                    },
                                )),
                        ),
                )
            })
            .child(form_field("Comment", Input::new(&self.comment_input).small()))
            .children(self.validation_error.as_ref().map(|err| {
                Label::new(err.clone()).text_xs().text_color(danger)
            }))
            .child(
                h_flex()
                    .pt(px(8.0))
                    .border_t_1()
                    .border_color(border)
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        Button::new("idx-dlg-cancel")
                            .small()
                            .ghost()
                            .label("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("idx-dlg-ok")
                            .small()
                            .primary()
                            .icon(Icon::new(LucideIcon::Check).xsmall())
                            .label("Stage Index")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.submit(window, cx);
                            })),
                    ),
            )
    }
}

// ---------------------------------------------------------------------------
// Small layout helpers
// ---------------------------------------------------------------------------

fn form_field(label: impl Into<SharedString>, input: impl IntoElement) -> impl IntoElement {
    v_flex()
        .gap(px(3.0))
        .child(Label::new(label).text_xs().font_medium())
        .child(input)
}
