//! High-performance Virtualized Result Data Grid with DBeaver-style formatting,
//! server-side column header sorting (`Order by <col> ASC/DESC`), SQL Filter Bar,
//! pagination (default `200`), view modes (`Grid` / `Text` / `Record`), and streaming export.

use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::{Arc, RwLock};

use chrono::{DateTime, Local};
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::{Disableable as _, StyledExt as _};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{
    Editor, EditorState, Input, InputEvent, InputState, highlight_characters,
};
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rbeaver_core::{
    CellValue, ColumnMeta, ColumnType, DEFAULT_FETCH_LIMIT, EditBuffer, EngineKind, ExportFormat,
    ExportOptions, FilterColumnHint, GenerateSqlKind, GridEditability, GridSortSpec, QueryRequest,
    ResultBatch, SortDirection, SqlGenTarget, cell_edit_block_reason, check_grid_editability,
    check_read_only, compute_text_column_widths, export_batch_to_writer, format_aligned_text_line,
    format_aligned_text_separator, format_cell_for_grid, format_cell_value_for_grid,
    format_csv_row, generate_fallback_create_table_sql, generate_sql_for_rows,
    infer_source_table_name, is_numeric_column_type, parse_cell_input, rewrite_query_for_grid,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::completion_provider::{
    SqlCompletionBinding, SqlCompletionProvider, trigger_smart_autocomplete,
};
use crate::export_dialog::ExportDialogView;
use crate::generated_sql_dialog::GeneratedSqlDialogView;
use crate::pipeline::{RetryPolicy, run_db_op};
use crate::sql_preview_dialog::SqlPreviewDialogView;
use crate::state::AppState;
use crate::tokio_bridge::TokioBridge;
use crate::ui::theme::UiTokens;
use crate::value_inspector::{InspectedCell, ValueInspectorEvent, ValueInspectorView};

pub const DATA_GRID_KEY_CONTEXT: &str = "DataGrid";
const FETCH_ALL_SAFETY_CAP: usize = 100_000;
const GUTTER_WIDTH_PX: f32 = 54.0;
const ROW_HEIGHT_PX: f32 = 24.0;
const HEADER_HEIGHT_PX: f32 = 28.0;
const DEFAULT_INSPECTOR_WIDTH_PX: f32 = 300.0;

fn uuid_key(id: Uuid) -> u64 {
    id.as_u128() as u64
}

actions!(
    rbeaver_grid,
    [
        CopySelection,
        OpenAdvancedCopy,
        SelectAllRows,
        MoveUp,
        MoveDown,
        MoveLeft,
        MoveRight,
        ExtendSelectionUp,
        ExtendSelectionDown,
        RefreshGrid,
        StartInlineEdit,
        CancelInlineEdit,
        TriggerFilterAutocomplete
    ]
);

/// Registers Data Grid keyboard shortcuts on the GPUI application.
pub fn register_keybindings(cx: &mut App) {
    cx.bind_keys([
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-c", CopySelection, Some(DATA_GRID_KEY_CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-c", CopySelection, Some(DATA_GRID_KEY_CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-c", OpenAdvancedCopy, Some(DATA_GRID_KEY_CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-c", OpenAdvancedCopy, Some(DATA_GRID_KEY_CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-a", SelectAllRows, Some(DATA_GRID_KEY_CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-a", SelectAllRows, Some(DATA_GRID_KEY_CONTEXT)),
        KeyBinding::new("up", MoveUp, Some(DATA_GRID_KEY_CONTEXT)),
        KeyBinding::new("down", MoveDown, Some(DATA_GRID_KEY_CONTEXT)),
        KeyBinding::new("shift-up", ExtendSelectionUp, Some(DATA_GRID_KEY_CONTEXT)),
        KeyBinding::new("shift-down", ExtendSelectionDown, Some(DATA_GRID_KEY_CONTEXT)),
        KeyBinding::new("left", MoveLeft, Some(DATA_GRID_KEY_CONTEXT)),
        KeyBinding::new("right", MoveRight, Some(DATA_GRID_KEY_CONTEXT)),
        KeyBinding::new("f5", RefreshGrid, Some(DATA_GRID_KEY_CONTEXT)),
        KeyBinding::new("f2", StartInlineEdit, Some(DATA_GRID_KEY_CONTEXT)),
        KeyBinding::new("escape", CancelInlineEdit, Some(DATA_GRID_KEY_CONTEXT)),
        KeyBinding::new(
            "ctrl-space",
            TriggerFilterAutocomplete,
            Some(DATA_GRID_KEY_CONTEXT),
        ),
    ]);
}

/// Active view mode for a Result Data Grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GridViewMode {
    Grid,
    Text,
    Record,
}

/// Formats DBeaver-style telemetry string:
/// `29 row(s) fetched - 0.189s (0.001s fetch), on YYYY-MM-DD at HH:MM:SS`
pub fn format_grid_telemetry(batch: &ResultBatch, fetched_at: DateTime<Local>) -> String {
    let total_secs = (batch.execution_time_ms + batch.fetch_time_ms) as f64 / 1000.0;
    let fetch_secs = batch.fetch_time_ms as f64 / 1000.0;
    let date = fetched_at.format("%Y-%m-%d");
    let time = fetched_at.format("%H:%M:%S");
    format!(
        "{}{} row(s) fetched - {:.3}s ({:.3}s fetch), on {} at {}",
        batch.row_count,
        if batch.has_more { "+" } else { "" },
        total_secs,
        fetch_secs,
        date,
        time
    )
}

/// Computes initial pixel widths for each column based on header label, type, and sampled rows.
pub fn compute_initial_column_widths(batch: &ResultBatch) -> Vec<f32> {
    let sample_rows = batch.row_count.min(30);
    batch
        .columns
        .iter()
        .enumerate()
        .map(|(col_idx, col)| {
            let mut max_chars = col.name.chars().count() + 7; // room for type icon + dropdown
            for row_idx in 0..sample_rows {
                let text = format_cell_for_grid(batch, row_idx, col_idx, true);
                let len = text.chars().count().min(42);
                if len > max_chars {
                    max_chars = len;
                }
            }
            let base = (max_chars as f32) * 7.6 + 26.0;
            let min_w = match col.data_type {
                ColumnType::Boolean => 92.0,
                ColumnType::Integer | ColumnType::Float | ColumnType::Decimal => 104.0,
                ColumnType::Date | ColumnType::Time => 124.0,
                ColumnType::DateTime | ColumnType::Timestamp => 176.0,
                ColumnType::Uuid => 220.0,
                _ => 112.0,
            };
            base.clamp(min_w, 320.0)
        })
        .collect()
}

/// Virtualized Result Data Grid view with server-side sort, SQL filter, pagination,
/// `Grid`/`Text`/`Record` modes, cell/row selection, clipboard copy, and streaming export.
pub struct DataGridView {
    grid_id: Uuid,
    app_state: Entity<AppState>,
    focus_handle: FocusHandle,

    connection_id: Option<Uuid>,
    database: Option<String>,
    base_sql: String,
    last_executed_sql: String,
    batch: Arc<ResultBatch>,
    fetched_at: DateTime<Local>,

    // View & display state
    view_mode: GridViewMode,
    thousands_sep: bool,
    col_widths: Arc<Vec<f32>>,
    resizing_col: Option<(usize, f32, f32)>,
    grid_h_scroll: ScrollHandle,
    grid_v_scroll: UniformListScrollHandle,

    // Selection state (`selected_col == None` means entire `selected_row` is selected)
    selected_row: Option<usize>,
    selected_col: Option<usize>,
    selected_rows: BTreeSet<usize>,
    selection_anchor: Option<usize>,
    context_menu_col: Option<usize>,

    // Inline editing & change staging (`EditBuffer`)
    edit_buffer: Arc<EditBuffer>,
    editing_cell: Option<(usize, usize)>,
    inline_input: Entity<InputState>,

    // Collapsible right-side Value Inspector panel
    inspector_open: bool,
    inspector_width: f32,
    resizing_inspector: Option<(f32, f32)>,
    inspector_view: Entity<ValueInspectorView>,
    inspector_needs_sync: bool,

    // Server-side filter / sort / pagination state
    active_filter: Option<String>,
    active_sort: Option<GridSortSpec>,
    fetch_size: usize,
    page_offset: u64,
    fetch_all_active: bool,

    // Inputs
    filter_input: Entity<EditorState>,
    filter_completion_provider: Rc<SqlCompletionProvider>,
    fetch_size_input: Entity<InputState>,

    // Async re-query state
    is_loading: bool,
    active_cancel: Option<CancellationToken>,
    last_error: Option<SharedString>,

    _subscriptions: Vec<Subscription>,
}

impl Drop for DataGridView {
    fn drop(&mut self) {
        if let Some(cancel) = self.active_cancel.take() {
            cancel.cancel();
        }
    }
}

impl Focusable for DataGridView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl DataGridView {
    pub fn new(
        app_state: Entity<AppState>,
        connection_id: Option<Uuid>,
        database: Option<String>,
        base_sql: String,
        batch: Arc<ResultBatch>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let col_widths = Arc::new(compute_initial_column_widths(&batch));
        let selected_row = if batch.row_count > 0 { Some(0) } else { None };
        let selected_col = if batch.row_count > 0 && !batch.columns.is_empty() {
            Some(0)
        } else {
            None
        };
        let mut selected_rows = BTreeSet::new();
        if let Some(r) = selected_row {
            selected_rows.insert(r);
        }
        let selection_anchor = selected_row;

        let initial_engine = connection_id
            .and_then(|cid| app_state.read(cx).find_connection(cid))
            .map(|c| c.engine)
            .unwrap_or(EngineKind::PostgreSql);
        let (catalog_cache, case_mode) = {
            let st = app_state.read(cx);
            (st.catalog_cache.clone(), st.completion_case_mode)
        };
        let filter_columns: Vec<FilterColumnHint> = batch
            .columns
            .iter()
            .map(|c| FilterColumnHint {
                name: c.original_name.as_deref().unwrap_or(c.name.as_str()).to_string(),
                raw_type: c.raw_type_name.to_string(),
                is_primary_key: c.is_primary_key,
                nullable: c.nullable,
            })
            .collect();
        let filter_binding = Arc::new(RwLock::new(SqlCompletionBinding {
            connection_id,
            engine: initial_engine,
            active_database: database.clone(),
            case_mode,
            filter_mode: true,
            filter_columns,
        }));
        let filter_completion_provider = Rc::new(SqlCompletionProvider::new(
            app_state.downgrade(),
            catalog_cache,
            filter_binding,
        ));
        let provider_for_filter = filter_completion_provider.clone();
        let filter_input = cx.new(|cx| {
            let mut editor = EditorState::new(window, cx)
                .language("sql")
                .line_number(false)
                .soft_wrap(false)
                .placeholder(
                    "Enter a SQL expression to filter results (Ctrl+Space for columns, Enter to apply)",
                );
            {
                let lsp = editor.lsp_mut();
                lsp.completion_provider = Some(provider_for_filter.clone());
                lsp.hover_provider = Some(provider_for_filter);
                lsp.completion_menu.max_width = px(380.0);
                lsp.set_completion_highlighter(Rc::new(highlight_characters));
            }
            editor
        });
        let fetch_size_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("200")
                .default_value(DEFAULT_FETCH_LIMIT.to_string())
        });
        let inline_input = cx.new(|cx| InputState::new(window, cx));
        let inspector_view = cx.new(|cx| ValueInspectorView::new(window, cx));

        let mut subscriptions = Vec::new();
        subscriptions.push(cx.subscribe_in(
            &filter_input,
            window,
            |this, state, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    this.apply_filter_from_input(cx);
                }
                InputEvent::Change => {
                    let current = state.read(cx).value().to_string();
                    if current.contains('\n') || current.contains('\r') {
                        let single_line = current.replace(['\r', '\n'], " ");
                        let trimmed = single_line.trim().to_string();
                        state.update(cx, |s, cx| {
                            s.set_value(trimmed, window, cx);
                        });
                        this.apply_filter_from_input(cx);
                    }
                }
                _ => {}
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &fetch_size_input,
            window,
            |this, _, event: &InputEvent, _window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.apply_fetch_size_from_input(cx);
                }
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &inline_input,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    this.commit_inline_edit(window, cx);
                }
                InputEvent::Blur => {
                    if this.editing_cell.is_some() {
                        this.commit_inline_edit(window, cx);
                    }
                }
                _ => {}
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &inspector_view,
            window,
            |this, _, event: &ValueInspectorEvent, _window, cx| match event {
                ValueInspectorEvent::ApplyCellEdit { row, col, value } => {
                    if this.editability(cx).is_editable() {
                        Arc::make_mut(&mut this.edit_buffer)
                            .set_cell(&this.batch, *row, *col, value.clone());
                        cx.notify();
                    }
                }
                ValueInspectorEvent::SetNull { row, col } => {
                    if this.editability(cx).is_editable() {
                        Arc::make_mut(&mut this.edit_buffer)
                            .set_cell(&this.batch, *row, *col, CellValue::Null);
                        cx.notify();
                    }
                }
                ValueInspectorEvent::ClosePanel => {
                    this.inspector_open = false;
                    cx.notify();
                }
            },
        ));

        Self {
            grid_id: Uuid::new_v4(),
            app_state,
            focus_handle: cx.focus_handle(),
            connection_id,
            database,
            last_executed_sql: base_sql.clone(),
            base_sql,
            batch,
            fetched_at: Local::now(),
            view_mode: GridViewMode::Grid,
            thousands_sep: true,
            col_widths,
            resizing_col: None,
            grid_h_scroll: ScrollHandle::new(),
            grid_v_scroll: UniformListScrollHandle::new(),
            selected_row,
            selected_col,
            selected_rows,
            selection_anchor,
            context_menu_col: None,
            edit_buffer: Arc::new(EditBuffer::new()),
            editing_cell: None,
            inline_input,
            inspector_open: true,
            inspector_width: DEFAULT_INSPECTOR_WIDTH_PX,
            resizing_inspector: None,
            inspector_view,
            inspector_needs_sync: true,
            active_filter: None,
            active_sort: None,
            fetch_size: DEFAULT_FETCH_LIMIT,
            page_offset: 0,
            fetch_all_active: false,
            filter_input,
            filter_completion_provider,
            fetch_size_input,
            is_loading: false,
            active_cancel: None,
            last_error: None,
            _subscriptions: subscriptions,
        }
    }

    /// Replaces the grid's backing result batch (e.g., when re-running a query into the same tab).
    pub fn set_batch(
        &mut self,
        connection_id: Option<Uuid>,
        database: Option<String>,
        base_sql: String,
        batch: Arc<ResultBatch>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_requery(cx);
        self.connection_id = connection_id;
        self.database = database;
        self.last_executed_sql = base_sql.clone();
        self.base_sql = base_sql;
        self.col_widths = Arc::new(compute_initial_column_widths(&batch));
        self.selected_row = if batch.row_count > 0 { Some(0) } else { None };
        self.selected_col = if batch.row_count > 0 && !batch.columns.is_empty() {
            Some(0)
        } else {
            None
        };
        self.selected_rows.clear();
        if let Some(r) = self.selected_row {
            self.selected_rows.insert(r);
        }
        self.selection_anchor = self.selected_row;
        self.batch = batch;
        self.fetched_at = Local::now();
        Arc::make_mut(&mut self.edit_buffer).clear();
        self.editing_cell = None;
        self.inspector_needs_sync = true;
        self.active_filter = None;
        self.active_sort = None;
        self.page_offset = 0;
        self.fetch_all_active = false;
        self.last_error = None;
        self.filter_input.update(cx, |s, cx| {
            s.set_value("", window, cx);
        });
        self.sync_filter_completion_binding(cx);
        cx.notify();
    }

    fn sync_filter_completion_binding(&self, cx: &App) {
        let engine = self.bound_engine(cx);
        let case_mode = self.app_state.read(cx).completion_case_mode;
        let filter_columns: Vec<FilterColumnHint> = self
            .batch
            .columns
            .iter()
            .map(|c| FilterColumnHint {
                name: c.original_name.as_deref().unwrap_or(c.name.as_str()).to_string(),
                raw_type: c.raw_type_name.to_string(),
                is_primary_key: c.is_primary_key,
                nullable: c.nullable,
            })
            .collect();
        if let Ok(mut b) = self.filter_completion_provider.binding().write() {
            b.connection_id = self.connection_id;
            b.engine = engine;
            b.active_database = self.database.clone();
            b.case_mode = case_mode;
            b.filter_mode = true;
            b.filter_columns = filter_columns;
        }
    }

    fn trigger_filter_autocomplete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_filter_completion_binding(cx);
        trigger_smart_autocomplete(
            self.filter_input.clone(),
            self.filter_completion_provider.clone(),
            window,
            cx,
        );
    }

    pub fn batch(&self) -> &Arc<ResultBatch> {
        &self.batch
    }

    fn bound_engine(&self, cx: &App) -> EngineKind {
        self.connection_id
            .and_then(|cid| self.app_state.read(cx).find_connection(cid))
            .map(|c| c.engine)
            .unwrap_or(EngineKind::PostgreSql)
    }

    fn is_connection_read_only(&self, cx: &App) -> bool {
        self.connection_id
            .and_then(|cid| self.app_state.read(cx).find_connection(cid))
            .map(|c| c.read_only)
            .unwrap_or(false)
    }

    fn editability(&self, cx: &App) -> GridEditability {
        let read_only = self.is_connection_read_only(cx);
        check_grid_editability(&self.batch, read_only, self.database.as_deref())
    }

    // -------------------------------------------------------------------------
    // Inline Editing, Change Staging (`EditBuffer`) & Value Inspector Sync
    // -------------------------------------------------------------------------

    fn sync_value_inspector(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.inspector_needs_sync = false;
        let editability = self.editability(cx);
        let editable = editability.is_editable();
        let read_only_reason = editability.read_only_tooltip();

        let inspected = self.selected_row.and_then(|row| {
            let col = self.selected_col.unwrap_or(0);
            let meta = self.batch.columns.get(col)?.clone();
            let value = self.edit_buffer.effective_cell(&self.batch, row, col)?;
            let is_dirty = self.edit_buffer.is_cell_dirty(&self.batch, row, col);
            let (cell_editable, cell_ro_reason) = if editable {
                if let Some(reason) = cell_edit_block_reason(&meta, &value) {
                    (false, Some(reason))
                } else {
                    (true, None)
                }
            } else {
                (false, read_only_reason.clone())
            };
            Some(InspectedCell {
                row,
                col,
                column: meta,
                value,
                is_dirty,
                editable: cell_editable,
                read_only_reason: cell_ro_reason,
            })
        });

        self.inspector_view.update(cx, |vi, cx| {
            vi.set_cell(inspected, window, cx);
        });
    }

    fn begin_inline_edit(
        &mut self,
        row: usize,
        col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let editability = self.editability(cx);
        if let Some(reason) = editability.read_only_tooltip() {
            self.last_error = Some(reason.into());
            cx.notify();
            return;
        }
        if row >= self.edit_buffer.total_display_rows(&self.batch)
            || col >= self.batch.columns.len()
        {
            return;
        }

        let effective_val = self
            .edit_buffer
            .effective_cell(&self.batch, row, col)
            .unwrap_or(CellValue::Null);
        if let Some(meta) = self.batch.columns.get(col)
            && let Some(reason) = cell_edit_block_reason(meta, &effective_val)
        {
            self.selected_row = Some(row);
            self.selected_col = Some(col);
            self.last_error = Some(reason.into());
            self.inspector_needs_sync = true;
            cx.notify();
            return;
        }

        self.selected_row = Some(row);
        self.selected_col = Some(col);
        self.editing_cell = Some((row, col));
        self.last_error = None;

        let initial_text = match effective_val {
            CellValue::Null => String::new(),
            CellValue::Bytes(b) => {
                let mut hex = String::with_capacity(2 + b.len() * 2);
                hex.push_str("0x");
                for byte in b.iter() {
                    use std::fmt::Write as _;
                    let _ = write!(&mut hex, "{byte:02X}");
                }
                hex
            }
            other => other.to_display_string().to_string(),
        };

        self.inline_input.update(cx, |input, cx| {
            input.set_value(initial_text, window, cx);
            input.focus(window, cx);
        });
        self.inspector_needs_sync = true;
        cx.notify();
    }

    fn commit_inline_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((row, col)) = self.editing_cell.take() else {
            return;
        };
        let Some(meta) = self.batch.columns.get(col) else {
            return;
        };

        let raw = self.inline_input.read(cx).value().to_string();
        match parse_cell_input(&raw, meta.data_type) {
            Ok(parsed) => {
                Arc::make_mut(&mut self.edit_buffer).set_cell(&self.batch, row, col, parsed);
                self.last_error = None;
            }
            Err(err) => {
                self.last_error = Some(err.into());
            }
        }
        self.inspector_needs_sync = true;
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn cancel_inline_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing_cell.take().is_some() {
            window.focus(&self.focus_handle, cx);
            cx.notify();
        }
    }

    fn set_selected_cell_null(&mut self, cx: &mut Context<Self>) {
        if let Some(reason) = self.editability(cx).read_only_tooltip() {
            self.last_error = Some(reason.into());
            cx.notify();
            return;
        }
        let (Some(row), Some(col)) = (self.selected_row, self.selected_col) else {
            return;
        };
        Arc::make_mut(&mut self.edit_buffer)
            .set_cell(&self.batch, row, col, CellValue::Null);
        self.editing_cell = None;
        self.inspector_needs_sync = true;
        cx.notify();
    }

    fn add_new_row(&mut self, cx: &mut Context<Self>) {
        if let Some(reason) = self.editability(cx).read_only_tooltip() {
            self.last_error = Some(reason.into());
            cx.notify();
            return;
        }
        let new_row = Arc::make_mut(&mut self.edit_buffer).add_empty_row(&self.batch);
        self.selected_row = Some(new_row);
        self.selected_rows.clear();
        self.selected_rows.insert(new_row);
        self.selection_anchor = Some(new_row);
        if self.selected_col.is_none() && !self.batch.columns.is_empty() {
            self.selected_col = Some(0);
        }
        self.editing_cell = None;
        self.inspector_needs_sync = true;
        cx.notify();
    }

    fn duplicate_selected_row(&mut self, cx: &mut Context<Self>) {
        if let Some(reason) = self.editability(cx).read_only_tooltip() {
            self.last_error = Some(reason.into());
            cx.notify();
            return;
        }
        let Some(row) = self.selected_row else {
            return;
        };
        if let Some(new_row) = Arc::make_mut(&mut self.edit_buffer).duplicate_row(&self.batch, row) {
            self.selected_row = Some(new_row);
            self.selected_rows.clear();
            self.selected_rows.insert(new_row);
            self.selection_anchor = Some(new_row);
            self.editing_cell = None;
            self.inspector_needs_sync = true;
            cx.notify();
        }
    }

    fn toggle_delete_selected_row(&mut self, cx: &mut Context<Self>) {
        if let Some(reason) = self.editability(cx).read_only_tooltip() {
            self.last_error = Some(reason.into());
            cx.notify();
            return;
        }
        let Some(row) = self.selected_row else {
            return;
        };
        let removed_inserted = Arc::make_mut(&mut self.edit_buffer).toggle_delete_row(&self.batch, row);
        if removed_inserted {
            let total = self.edit_buffer.total_display_rows(&self.batch);
            self.selected_row = if total == 0 {
                None
            } else {
                Some(row.min(total - 1))
            };
            self.selected_rows.clear();
            if let Some(r) = self.selected_row {
                self.selected_rows.insert(r);
            }
            self.selection_anchor = self.selected_row;
        }
        self.editing_cell = None;
        self.inspector_needs_sync = true;
        cx.notify();
    }

    fn discard_all_edits(&mut self, cx: &mut Context<Self>) {
        Arc::make_mut(&mut self.edit_buffer).clear();
        self.editing_cell = None;
        let total = self.batch.row_count;
        if let Some(r) = self.selected_row
            && r >= total
        {
            self.selected_row = if total == 0 { None } else { Some(total - 1) };
        }
        self.selected_rows.retain(|&r| r < total);
        if self.selected_rows.is_empty()
            && let Some(r) = self.selected_row
        {
            self.selected_rows.insert(r);
        }
        self.selection_anchor = self.selected_row;
        self.last_error = None;
        self.inspector_needs_sync = true;
        self.app_state.update(cx, |s, cx| {
            s.set_status("Discarded staged grid changes", cx);
        });
        cx.notify();
    }

    fn open_sql_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing_cell.is_some() {
            self.commit_inline_edit(window, cx);
        }
        if !self.edit_buffer.has_changes() {
            return;
        }

        let Some(conn_id) = self.connection_id else {
            self.last_error = Some("No active connection bound to this grid.".into());
            cx.notify();
            return;
        };

        let target = match self.editability(cx) {
            GridEditability::Editable(t) => t,
            GridEditability::ReadOnly(reason) => {
                self.last_error = Some(reason.tooltip().into());
                cx.notify();
                return;
            }
        };

        let ops = match self.edit_buffer.to_dml_ops(&self.batch, &target) {
            Ok(ops) => ops,
            Err(err) => {
                self.last_error = Some(err.to_string().into());
                cx.notify();
                return;
            }
        };
        if ops.is_empty() {
            return;
        }

        let engine = self.bound_engine(cx);
        let statements = match engine {
            EngineKind::MySql | EngineKind::MariaDb => {
                rbeaver_driver_mysql::generate_mysql_dml(
                    target.schema.as_deref(),
                    &target.table,
                    &ops,
                )
            }
            EngineKind::PostgreSql => rbeaver_driver_postgres::generate_postgres_dml(
                target.schema.as_deref(),
                &target.table,
                &ops,
            ),
        };

        let statements = match statements {
            Ok(s) => s,
            Err(err) => {
                self.last_error = Some(err.to_string().into());
                cx.notify();
                return;
            }
        };

        let summary = self.edit_buffer.summary();
        let grid_weak = cx.entity().downgrade();
        let app_state = self.app_state.clone();
        let database = self.database.clone();

        SqlPreviewDialogView::open(
            app_state.clone(),
            conn_id,
            database,
            statements,
            summary,
            move |affected, elapsed_ms, _window, cx| {
                let _ = grid_weak.update(cx, |grid, cx| {
                    Arc::make_mut(&mut grid.edit_buffer).clear();
                    grid.editing_cell = None;
                    grid.inspector_needs_sync = true;
                    grid.app_state.update(cx, |s, cx| {
                        s.set_status(
                            format!(
                                "Persisted grid changes ({affected} row(s) affected in {elapsed_ms} ms)"
                            ),
                            cx,
                        );
                    });
                    grid.requery(cx);
                });
            },
            window,
            cx,
        );
    }

    // -------------------------------------------------------------------------
    // Server-side Filter / Sort / Pagination Re-Query
    // -------------------------------------------------------------------------

    fn apply_filter_from_input(&mut self, cx: &mut Context<Self>) {
        let raw = self.filter_input.read(cx).value().trim().to_string();
        self.active_filter = if raw.is_empty() { None } else { Some(raw) };
        self.page_offset = 0;
        self.fetch_all_active = false;
        self.requery(cx);
    }

    fn clear_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter_input.update(cx, |s, cx| {
            s.set_value("", window, cx);
        });
        if self.active_filter.is_some() {
            self.active_filter = None;
            self.page_offset = 0;
            self.fetch_all_active = false;
            self.requery(cx);
        } else {
            cx.notify();
        }
    }

    fn set_sort(&mut self, col_idx: usize, direction: SortDirection, cx: &mut Context<Self>) {
        let Some(col) = self.batch.columns.get(col_idx) else {
            return;
        };
        self.active_sort = Some(GridSortSpec::from_column(col, direction));
        self.page_offset = 0;
        self.fetch_all_active = false;
        self.requery(cx);
    }

    fn clear_sort(&mut self, cx: &mut Context<Self>) {
        if self.active_sort.is_some() {
            self.active_sort = None;
            self.page_offset = 0;
            self.fetch_all_active = false;
            self.requery(cx);
        }
    }

    fn apply_fetch_size_from_input(&mut self, cx: &mut Context<Self>) {
        let raw = self.fetch_size_input.read(cx).value().trim().to_string();
        if let Ok(parsed) = raw.parse::<usize>() {
            let clamped = parsed.clamp(1, FETCH_ALL_SAFETY_CAP);
            if clamped != self.fetch_size || self.fetch_all_active {
                self.fetch_size = clamped;
                self.page_offset = 0;
                self.fetch_all_active = false;
                self.requery(cx);
            }
        }
    }

    fn goto_first_page(&mut self, cx: &mut Context<Self>) {
        if self.page_offset > 0 || self.fetch_all_active {
            self.page_offset = 0;
            self.fetch_all_active = false;
            self.requery(cx);
        }
    }

    fn goto_prev_page(&mut self, cx: &mut Context<Self>) {
        if self.page_offset > 0 {
            self.page_offset = self.page_offset.saturating_sub(self.fetch_size as u64);
            self.fetch_all_active = false;
            self.requery(cx);
        }
    }

    fn goto_next_page(&mut self, cx: &mut Context<Self>) {
        if self.batch.has_more {
            self.page_offset = self.page_offset.saturating_add(self.fetch_size as u64);
            self.fetch_all_active = false;
            self.requery(cx);
        }
    }

    fn trigger_fetch_all(&mut self, cx: &mut Context<Self>) {
        self.page_offset = 0;
        self.fetch_all_active = true;
        self.requery(cx);
    }

    fn cancel_requery(&mut self, cx: &mut Context<Self>) {
        if let Some(cancel) = self.active_cancel.take() {
            cancel.cancel();
            self.is_loading = false;
            cx.notify();
        }
    }

    fn requery(&mut self, cx: &mut Context<Self>) {
        if self.is_loading {
            self.cancel_requery(cx);
        }

        let Some(conn_id) = self.connection_id else {
            self.last_error = Some("No active connection bound to this result grid.".into());
            cx.notify();
            return;
        };

        let (engine, read_only, target_db) = {
            let state = self.app_state.read(cx);
            let Some(conn_cfg) = state.find_connection(conn_id) else {
                self.last_error = Some("Connection profile not found.".into());
                cx.notify();
                return;
            };
            let db = self
                .database
                .clone()
                .or_else(|| state.sessions.get(&conn_id).and_then(|a| a.active_database.clone()))
                .or_else(|| conn_cfg.default_database.clone());
            (conn_cfg.engine, conn_cfg.read_only, db)
        };
        let effective_limit = if self.fetch_all_active {
            FETCH_ALL_SAFETY_CAP
        } else {
            self.fetch_size.max(1)
        };

        // Request `effective_limit + 1` in SQL so the driver detects `has_more` without fetching extra rows.
        let sql_limit = if self.fetch_all_active {
            None
        } else {
            Some(effective_limit.saturating_add(1))
        };
        let sql_offset = if self.fetch_all_active || self.page_offset == 0 {
            None
        } else {
            Some(self.page_offset)
        };

        let rewritten = rewrite_query_for_grid(
            &self.base_sql,
            engine,
            self.active_filter.as_deref(),
            self.active_sort.as_ref(),
            sql_limit,
            sql_offset,
        );

        if let Err(err) = check_read_only(&rewritten, read_only) {
            self.last_error = Some(err.to_string().into());
            cx.notify();
            return;
        }

        let cancel = CancellationToken::new();
        self.active_cancel = Some(cancel.clone());
        self.is_loading = true;
        self.last_error = None;
        self.last_executed_sql = rewritten.clone();

        let app_state = self.app_state.clone();
        app_state.update(cx, |s, cx| {
            s.set_status("Refreshing result grid...", cx);
        });
        cx.notify();

        let db_for_op = target_db.clone();
        let (_cancel, rx) = run_db_op(
            &app_state,
            conn_id,
            "Querying data...",
            target_db,
            RetryPolicy::ReconnectAndRetryOnce,
            Some(cancel),
            move |session, cancel| {
                let sql = rewritten.clone();
                let db = db_for_op.clone();
                async move {
                    let req = QueryRequest::new(sql)
                        .with_limit(effective_limit)
                        .with_optional_database(db);
                    session.execute_query(req, cancel).await
                }
            },
            cx,
        );

        cx.spawn(async move |this, cx| {
            let (res, elapsed) = rx.await.unwrap_or_else(|_| {
                (
                    Err(rbeaver_core::CoreError::ConnectionFailed(
                        "Background grid query was aborted".to_string(),
                    )),
                    std::time::Duration::ZERO,
                )
            });
            let elapsed_ms = elapsed.as_millis() as u64;
            let _ = this.update(cx, |grid, cx| {
                grid.is_loading = false;
                grid.active_cancel = None;

                match res {
                    Ok(new_batch) => {
                        let new_arc = Arc::new(new_batch);
                        if new_arc.columns.len() != grid.col_widths.len() {
                            grid.col_widths = Arc::new(compute_initial_column_widths(&new_arc));
                        }
                        if new_arc.row_count == 0 {
                            grid.selected_row = None;
                            grid.selected_col = None;
                            grid.selected_rows.clear();
                            grid.selection_anchor = None;
                        } else {
                            let r = grid
                                .selected_row
                                .unwrap_or(0)
                                .min(new_arc.row_count - 1);
                            grid.selected_row = Some(r);
                            grid.selected_rows.retain(|&idx| idx < new_arc.row_count);
                            if grid.selected_rows.is_empty() {
                                grid.selected_rows.insert(r);
                            }
                            grid.selection_anchor = Some(r);
                            if let Some(c) = grid.selected_col {
                                grid.selected_col = if new_arc.columns.is_empty() {
                                    None
                                } else {
                                    Some(c.min(new_arc.columns.len() - 1))
                                };
                            }
                        }
                        let rows = new_arc.row_count;
                        let more = new_arc.has_more;
                        grid.batch = new_arc;
                        grid.fetched_at = Local::now();
                        Arc::make_mut(&mut grid.edit_buffer).clear();
                        grid.editing_cell = None;
                        grid.inspector_needs_sync = true;
                        grid.last_error = None;

                        grid.app_state.update(cx, |s, cx| {
                            s.last_latency_ms = Some(elapsed_ms);
                            s.set_status(
                                format!(
                                    "Grid loaded {rows}{} row(s) in {elapsed_ms} ms",
                                    if more { "+" } else { "" }
                                ),
                                cx,
                            );
                        });
                    }
                    Err(err) => {
                        grid.last_error = Some(err.to_string().into());
                        grid.app_state.update(cx, |s, cx| {
                            s.set_status(format!("Grid query failed: {err}"), cx);
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    // -------------------------------------------------------------------------
    // Selection, Keyboard Navigation & Clipboard Copy
    // -------------------------------------------------------------------------

    fn select_cell(&mut self, row: usize, col: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.handle_row_click(row, col, Modifiers::default(), window, cx);
    }

    fn handle_row_click(
        &mut self,
        row: usize,
        col: Option<usize>,
        modifiers: Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let total_rows = self.edit_buffer.total_display_rows(&self.batch);
        if row >= total_rows {
            return;
        }
        if self.editing_cell.is_some() && self.editing_cell != col.map(|c| (row, c)) {
            self.commit_inline_edit(window, cx);
        }

        let toggle_mod = if cfg!(target_os = "macos") {
            modifiers.platform
        } else {
            modifiers.control
        };

        if modifiers.shift {
            let anchor = self.selection_anchor.unwrap_or(row).min(total_rows - 1);
            let (start, end) = if anchor <= row {
                (anchor, row)
            } else {
                (row, anchor)
            };
            self.selected_rows.clear();
            for r in start..=end {
                self.selected_rows.insert(r);
            }
            self.selected_row = Some(row);
            self.selected_col = col.filter(|&c| c < self.batch.columns.len());
        } else if toggle_mod {
            if self.selected_rows.contains(&row) {
                if self.selected_rows.len() > 1 {
                    self.selected_rows.remove(&row);
                    if self.selected_row == Some(row) {
                        self.selected_row = self.selected_rows.iter().next_back().copied();
                    }
                }
            } else {
                self.selected_rows.insert(row);
                self.selected_row = Some(row);
                self.selected_col = col.filter(|&c| c < self.batch.columns.len());
                self.selection_anchor = Some(row);
            }
        } else {
            self.selected_rows.clear();
            self.selected_rows.insert(row);
            self.selection_anchor = Some(row);
            self.selected_row = Some(row);
            self.selected_col = col.filter(|&c| c < self.batch.columns.len());
        }

        self.inspector_needs_sync = true;
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn select_all_rows(&mut self, cx: &mut Context<Self>) {
        let total_rows = self.edit_buffer.total_display_rows(&self.batch);
        if total_rows == 0 || self.editing_cell.is_some() {
            return;
        }
        self.selected_rows.clear();
        for r in 0..total_rows {
            self.selected_rows.insert(r);
        }
        if self.selected_row.is_none() {
            self.selected_row = Some(0);
        }
        if self.selection_anchor.is_none() {
            self.selection_anchor = self.selected_row;
        }
        self.inspector_needs_sync = true;
        cx.notify();
    }

    fn extend_selection_vertical(&mut self, dr: isize, cx: &mut Context<Self>) {
        let total_rows = self.edit_buffer.total_display_rows(&self.batch);
        if total_rows == 0 || self.editing_cell.is_some() {
            return;
        }
        let cur_r = self.selected_row.unwrap_or(0) as isize;
        let next_r = (cur_r + dr).clamp(0, (total_rows - 1) as isize) as usize;
        let anchor = self.selection_anchor.unwrap_or(cur_r.max(0) as usize).min(total_rows - 1);
        let (start, end) = if anchor <= next_r {
            (anchor, next_r)
        } else {
            (next_r, anchor)
        };
        self.selected_rows.clear();
        for r in start..=end {
            self.selected_rows.insert(r);
        }
        self.selected_row = Some(next_r);
        self.selection_anchor = Some(anchor);
        self.inspector_needs_sync = true;
        cx.notify();
    }

    fn ensure_row_selected_for_context_menu(
        &mut self,
        row: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let total_rows = self.edit_buffer.total_display_rows(&self.batch);
        if row >= total_rows {
            return;
        }
        let target_col = self
            .context_menu_col
            .filter(|&c| c < self.batch.columns.len());
        if !self.selected_rows.contains(&row) {
            self.selected_rows.clear();
            self.selected_rows.insert(row);
            self.selected_row = Some(row);
            self.selection_anchor = Some(row);
            self.selected_col = target_col;
        } else if self.selected_rows.len() == 1 {
            if target_col.is_none() {
                self.selected_col = None;
            } else if self.selected_col.is_some() {
                self.selected_col = target_col;
            }
        }
        self.inspector_needs_sync = true;
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn ordered_selected_rows(&self) -> Vec<usize> {
        let total_rows = self.edit_buffer.total_display_rows(&self.batch);
        let mut rows: Vec<usize> = self
            .selected_rows
            .iter()
            .copied()
            .filter(|&r| r < total_rows)
            .collect();
        if rows.is_empty()
            && let Some(r) = self.selected_row
            && r < total_rows
        {
            rows.push(r);
        }
        rows
    }

    fn move_selection(&mut self, dr: isize, dc: isize, cx: &mut Context<Self>) {
        let total_rows = self.edit_buffer.total_display_rows(&self.batch);
        if total_rows == 0 || self.batch.columns.is_empty() || self.editing_cell.is_some() {
            return;
        }
        let cur_r = self.selected_row.unwrap_or(0) as isize;
        let cur_c = self.selected_col.unwrap_or(0) as isize;
        let next_r = (cur_r + dr).clamp(0, (total_rows - 1) as isize) as usize;
        let next_c = (cur_c + dc).clamp(0, (self.batch.columns.len() - 1) as isize) as usize;
        self.selected_row = Some(next_r);
        self.selected_col = Some(next_c);
        self.selected_rows.clear();
        self.selected_rows.insert(next_r);
        self.selection_anchor = Some(next_r);
        self.inspector_needs_sync = true;
        cx.notify();
    }

    fn copy_selection_to_clipboard(&mut self, cx: &mut Context<Self>) {
        if self.editing_cell.is_some() {
            return;
        }
        let rows = self.ordered_selected_rows();
        if rows.is_empty() {
            return;
        }

        let (copied, status_label) = if rows.len() == 1 && self.selected_col.is_some() {
            let row = rows[0];
            let col = self.selected_col.unwrap();
            let text = match self.edit_buffer.effective_cell(&self.batch, row, col) {
                Some(cell) if !cell.is_null() => cell.to_display_string().to_string(),
                _ => String::new(),
            };
            (text, "Copied cell value to clipboard".to_string())
        } else {
            let lines: Vec<String> = rows
                .iter()
                .map(|&row| {
                    let fields: Vec<String> = (0..self.batch.columns.len())
                        .map(|c| match self.edit_buffer.effective_cell(&self.batch, row, c) {
                            Some(cell) if !cell.is_null() => cell.to_display_string().to_string(),
                            _ => String::new(),
                        })
                        .collect();
                    format_csv_row(&fields)
                })
                .collect();
            let label = if rows.len() == 1 {
                "Copied 1 row (CSV) to clipboard".to_string()
            } else {
                format!("Copied {} rows (CSV) to clipboard", rows.len())
            };
            (lines.join("\n"), label)
        };

        cx.write_to_clipboard(ClipboardItem::new_string(copied));
        self.app_state.update(cx, |s, cx| {
            s.set_status(status_label, cx);
        });
    }

    fn copy_column_names(&mut self, cx: &mut Context<Self>) {
        let text = if self.selected_rows.len() == 1
            && let Some(col_idx) = self.selected_col
            && let Some(col) = self.batch.columns.get(col_idx)
        {
            col.name.to_string()
        } else {
            self.batch
                .columns
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        };
        if text.is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.app_state.update(cx, |s, cx| {
            s.set_status("Copied column name(s) to clipboard", cx);
        });
    }

    fn copy_row_numbers(&mut self, cx: &mut Context<Self>) {
        let rows = self.ordered_selected_rows();
        if rows.is_empty() {
            return;
        }
        let text = rows
            .iter()
            .map(|&r| (self.page_offset + (r as u64) + 1).to_string())
            .collect::<Vec<_>>()
            .join("\n");
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.app_state.update(cx, |s, cx| {
            s.set_status("Copied row number(s) to clipboard", cx);
        });
    }

    fn copy_selected_as_format(&mut self, format: ExportFormat, cx: &mut Context<Self>) {
        let rows: Vec<usize> = self
            .ordered_selected_rows()
            .into_iter()
            .filter(|&r| r < self.batch.row_count)
            .collect();
        if rows.is_empty() {
            return;
        }
        let (schema, table) = self.resolve_source_schema_and_table();
        let engine = self.bound_engine(cx);
        let batch = self.batch.clone();
        let row_count = rows.len();
        let options = ExportOptions {
            format,
            include_headers: true,
            null_representation: String::new(),
            table_name: table,
            schema_name: schema,
            engine,
            pretty_json: true,
            row_indices: Some(rows),
        };
        let fmt_label = match format {
            ExportFormat::Csv => "CSV",
            ExportFormat::Tsv => "TSV",
            ExportFormat::Json => "JSON",
            ExportFormat::SqlInsert => "SQL",
            ExportFormat::Xml => "XML",
        };

        let rx = TokioBridge::spawn_blocking(move || -> Result<(String, usize), String> {
            let mut buf = Vec::with_capacity(4096);
            let exported =
                export_batch_to_writer(&batch, &options, &mut buf).map_err(|e| e.to_string())?;
            let text = String::from_utf8(buf).map_err(|e| e.to_string())?;
            Ok((text, exported))
        });

        cx.spawn(async move |this, cx| {
            let Ok(res) = rx.await else {
                return;
            };
            let _ = this.update(cx, |grid, cx| match res {
                Ok((text, exported)) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    grid.app_state.update(cx, |s, cx| {
                        s.set_status(
                            format!("Copied {exported} row(s) as {fmt_label} to clipboard"),
                            cx,
                        );
                    });
                }
                Err(err) => {
                    grid.app_state.update(cx, |s, cx| {
                        s.set_status(
                            format!("Copy as {fmt_label} failed for {row_count} row(s): {err}"),
                            cx,
                        );
                    });
                }
            });
        })
        .detach();
    }

    fn auto_fit_column(&mut self, col_idx: usize, cx: &mut Context<Self>) {
        let Some(col) = self.batch.columns.get(col_idx) else {
            return;
        };
        let sample = self.batch.row_count.min(200);
        let mut max_chars = col.name.chars().count() + 7;
        for r in 0..sample {
            let text = format_cell_for_grid(&self.batch, r, col_idx, self.thousands_sep);
            let len = text.chars().count().min(72);
            if len > max_chars {
                max_chars = len;
            }
        }
        let width = ((max_chars as f32) * 7.6 + 26.0).clamp(80.0, 520.0);
        if let Some(slot) = Arc::make_mut(&mut self.col_widths).get_mut(col_idx) {
            *slot = width;
            cx.notify();
        }
    }

    fn resolve_source_schema_and_table(&self) -> (Option<String>, String) {
        let raw_table = infer_source_table_name(&self.base_sql, &self.batch.columns)
            .unwrap_or_else(|| "query_result".to_string());
        let (split_schema, clean_table) = if let Some((s, t)) = raw_table.split_once('.') {
            (
                Some(s.trim_matches(|c| c == '`' || c == '"').to_string()),
                t.trim_matches(|c| c == '`' || c == '"').to_string(),
            )
        } else {
            (None, raw_table.trim_matches(|c| c == '`' || c == '"').to_string())
        };
        let schema = self
            .batch
            .columns
            .iter()
            .filter_map(|c| c.source_schema.as_deref())
            .find(|s| !s.is_empty())
            .map(str::to_string)
            .or(split_schema)
            .or_else(|| self.database.clone());
        (schema, clean_table)
    }

    fn open_export_dialog_for_selection(
        &self,
        default_selected_only: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (schema, table) = self.resolve_source_schema_and_table();
        let engine = self.bound_engine(cx);
        let selected: Vec<usize> = self
            .ordered_selected_rows()
            .into_iter()
            .filter(|&r| r < self.batch.row_count)
            .collect();
        let selected_opt = if selected.is_empty() {
            None
        } else {
            Some(selected)
        };
        ExportDialogView::open(
            self.batch.clone(),
            table,
            schema,
            engine,
            selected_opt,
            default_selected_only,
            window,
            cx,
        );
    }

    fn open_generate_sql_dialog(
        &self,
        kind: GenerateSqlKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (schema, table) = self.resolve_source_schema_and_table();
        let engine = self.bound_engine(cx);
        let target = SqlGenTarget {
            engine,
            schema: schema.as_deref(),
            table: &table,
        };
        let table_label = target.qualified_name();

        if kind == GenerateSqlKind::Create {
            let fallback_sql = generate_fallback_create_table_sql(&self.batch.columns, &target);
            GeneratedSqlDialogView::open_create_table(
                self.app_state.clone(),
                self.connection_id,
                self.database.clone(),
                schema,
                table,
                engine,
                fallback_sql,
                window,
                cx,
            );
            return;
        }

        let rows = self.ordered_selected_rows();
        if rows.is_empty() {
            return;
        }
        let sql = generate_sql_for_rows(
            &self.batch,
            Some(&self.edit_buffer),
            &rows,
            self.selected_col,
            &target,
            kind,
        );
        GeneratedSqlDialogView::open(kind, table_label, engine, rows.len(), sql, window, cx);
    }

    // -------------------------------------------------------------------------
    // UI Rendering
    // -------------------------------------------------------------------------

    fn render_filter_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let accent = UiTokens::accent_blue(theme);

        let table_preview: SharedString =
            infer_source_table_name(&self.base_sql, &self.batch.columns)
                .unwrap_or_else(|| {
                    let compact: String = self
                        .base_sql
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ");
                    if compact.chars().count() > 24 {
                        let p: String = compact.chars().take(23).collect();
                        format!("{p}…")
                    } else {
                        compact
                    }
                })
                .into();

        let has_filter = self.active_filter.is_some();

        h_flex()
            .h(px(34.0))
            .px(px(6.0))
            .gap(px(6.0))
            .items_center()
            .border_b_1()
            .border_color(border)
            .bg(theme.sidebar)
            // Query / table preview badge
            .child(
                h_flex()
                    .h(px(22.0))
                    .px(px(7.0))
                    .gap(px(4.0))
                    .items_center()
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(border)
                    .bg(theme.background)
                    .child(Icon::new(LucideIcon::Table).xsmall().text_color(muted))
                    .child(
                        Label::new(table_preview)
                            .text_xs()
                            .font_medium()
                            .max_w(px(150.0))
                            .truncate(),
                    ),
            )
            // SQL Filter input (with SQL syntax highlighting + Ctrl+Space autocomplete)
            .child(
                div()
                    .flex_1()
                    .min_w(px(160.0))
                    .h(px(26.0))
                    .child(Editor::new(&self.filter_input).xsmall().h(px(26.0))),
            )
            // Apply / Clear filter buttons
            .child(
                Button::new(("grid-filter-apply", uuid_key(self.grid_id)))
                    .xsmall()
                    .primary()
                    .disabled(self.is_loading)
                    .label("Apply")
                    .tooltip("Apply SQL WHERE filter (Enter)")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.apply_filter_from_input(cx);
                    })),
            )
            .child(
                Button::new(("grid-filter-clear", uuid_key(self.grid_id)))
                    .xsmall()
                    .ghost()
                    .disabled(!has_filter && self.filter_input.read(cx).value().is_empty())
                    .label("Clear")
                    .tooltip("Clear SQL filter")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.clear_filter(window, cx);
                    })),
            )
            // Active sort pill
            .when_some(self.active_sort.clone(), |row, sort| {
                let arrow = match sort.direction {
                    SortDirection::Asc => "↑",
                    SortDirection::Desc => "↓",
                };
                row.child(
                    h_flex()
                        .h(px(22.0))
                        .px(px(6.0))
                        .gap(px(4.0))
                        .items_center()
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(accent.opacity(0.55))
                        .bg(accent.opacity(0.14))
                        .child(
                            Label::new(format!("{} {}", sort.label_column(), arrow))
                                .text_xs()
                                .font_medium()
                                .text_color(accent),
                        )
                        .child(
                            div()
                                .id(("grid-clear-sort-pill", uuid_key(self.grid_id)))
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.clear_sort(cx);
                                }))
                                .child(Icon::new(LucideIcon::X).xsmall().text_color(accent)),
                        ),
                )
            })
    }

    fn render_mode_switcher(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let mode = self.view_mode;

        v_flex()
            .w(px(34.0))
            .h_full()
            .flex_shrink_0()
            .py(px(6.0))
            .gap(px(4.0))
            .items_center()
            .border_r_1()
            .border_color(border)
            .bg(theme.sidebar)
            .child(
                Button::new(("mode-grid", uuid_key(self.grid_id)))
                    .xsmall()
                    .when(mode == GridViewMode::Grid, |b| b.primary())
                    .when(mode != GridViewMode::Grid, |b| b.ghost())
                    .icon(Icon::new(LucideIcon::Table).xsmall())
                    .tooltip("Grid View (Virtualized Table)")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.view_mode = GridViewMode::Grid;
                        cx.notify();
                    })),
            )
            .child(
                Button::new(("mode-text", uuid_key(self.grid_id)))
                    .xsmall()
                    .when(mode == GridViewMode::Text, |b| b.primary())
                    .when(mode != GridViewMode::Text, |b| b.ghost())
                    .icon(Icon::new(LucideIcon::FileText).xsmall())
                    .tooltip("Text View (Aligned Plain Text)")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.view_mode = GridViewMode::Text;
                        cx.notify();
                    })),
            )
            .child(
                Button::new(("mode-record", uuid_key(self.grid_id)))
                    .xsmall()
                    .when(mode == GridViewMode::Record, |b| b.primary())
                    .when(mode != GridViewMode::Record, |b| b.ghost())
                    .icon(Icon::new(LucideIcon::List).xsmall())
                    .tooltip("Record View (Single Row Transposed Key-Value)")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.view_mode = GridViewMode::Record;
                        if this.selected_row.is_none() && this.batch.row_count > 0 {
                            this.selected_row = Some(0);
                        }
                        cx.notify();
                    })),
            )
    }

    fn render_grid_mode(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let header_bg = theme.sidebar;
        let accent = UiTokens::accent_blue(theme);

        let row_count = self.edit_buffer.total_display_rows(&self.batch);
        let col_count = self.batch.columns.len();
        let col_widths = self.col_widths.clone();
        let total_cols_w: f32 = col_widths.iter().sum();
        let total_width = px(GUTTER_WIDTH_PX + total_cols_w);

        let batch_for_rows = self.batch.clone();
        let edit_buffer_for_rows = self.edit_buffer.clone();
        let editing_cell = self.editing_cell;
        let inline_input = self.inline_input.clone();
        let thousands_sep = self.thousands_sep;
        let page_offset = self.page_offset;
        let selected_row = self.selected_row;
        let selected_col = self.selected_col;
        let selected_rows = self.selected_rows.clone();
        let grid_entity = cx.entity().downgrade();
        let grid_entity_header = cx.entity().downgrade();
        let active_sort = self.active_sort.clone();
        let grid_id = self.grid_id;
        let h_scroll = self.grid_h_scroll.clone();
        let v_scroll = self.grid_v_scroll.clone();

        div()
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .overflow_hidden()
            .child(
                div()
                    .id(("dg-scroll-x", uuid_key(grid_id)))
                    .size_full()
                    .overflow_x_scroll()
                    .restrict_scroll_to_axis()
                    .track_scroll(&h_scroll)
                    .child(
                        v_flex()
                            .w(total_width)
                            .min_w_full()
                            .h_full()
                    // Sticky Column Header Row
                    .child(
                        h_flex()
                            .h(px(HEADER_HEIGHT_PX))
                            .w_full()
                            .flex_shrink_0()
                            .bg(header_bg)
                            .border_b_1()
                            .border_color(border)
                            // Gutter header `#`
                            .child(
                                h_flex()
                                    .w(px(GUTTER_WIDTH_PX))
                                    .h_full()
                                    .flex_shrink_0()
                                    .px(px(6.0))
                                    .items_center()
                                    .justify_end()
                                    .border_r_1()
                                    .border_color(border)
                                    .child(Label::new("#").text_xs().text_color(muted)),
                            )
                            // Data column headers
                            .children(self.batch.columns.iter().enumerate().map(|(col_idx, col)| {
                                let w = col_widths.get(col_idx).copied().unwrap_or(140.0);
                                let orig_name = col.effective_column_name().to_string();
                                let col_display = col.name.to_string();

                                let col_sort_dir = active_sort.as_ref().and_then(|s| {
                                    if s.display_name == col.name.as_str()
                                        || s.label_column() == orig_name
                                    {
                                        Some(s.direction)
                                    } else {
                                        None
                                    }
                                });
                                let has_any_sort = active_sort.is_some();

                                let ge_menu = grid_entity_header.clone();
                                let orig_for_menu = orig_name.clone();
                                let display_for_copy = col_display.clone();

                                h_flex()
                                    .w(px(w))
                                    .h_full()
                                    .flex_shrink_0()
                                    .items_center()
                                    .border_r_1()
                                    .border_color(border)
                                    .overflow_hidden()
                                    // Main header content
                                    .child(
                                        h_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .h_full()
                                            .pl(px(6.0))
                                            .pr(px(2.0))
                                            .gap(px(4.0))
                                            .items_center()
                                            .overflow_hidden()
                                            .child(render_column_type_badge(col.data_type, theme))
                                            .when(col.is_primary_key, |row| {
                                                row.child(
                                                    Icon::new(LucideIcon::KeyRound)
                                                        .xsmall()
                                                        .text_color(UiTokens::pk_gold(theme)),
                                                )
                                            })
                                            .child(
                                                Label::new(col_display)
                                                    .text_xs()
                                                    .font_semibold()
                                                    .truncate(),
                                            )
                                            .when_some(col_sort_dir, |row, dir| {
                                                let arrow = match dir {
                                                    SortDirection::Asc => "↑",
                                                    SortDirection::Desc => "↓",
                                                };
                                                row.child(
                                                    Label::new(arrow)
                                                        .text_xs()
                                                        .font_bold()
                                                        .text_color(accent),
                                                )
                                            }),
                                    )
                                    // DBeaver-style column header dropdown (`▼`)
                                    .child(
                                        Button::new((
                                            "dg-col-menu",
                                            uuid_key(grid_id).wrapping_add(col_idx as u64 + 1),
                                        ))
                                        .xsmall()
                                        .ghost()
                                        .icon(
                                            Icon::new(LucideIcon::ChevronDown)
                                                .xsmall()
                                                .text_color(muted),
                                        )
                                        .dropdown_menu(move |menu: PopupMenu, _window, _cx| {
                                            let ge_asc = ge_menu.clone();
                                            let ge_desc = ge_menu.clone();
                                            let ge_clear = ge_menu.clone();
                                            let ge_fit = ge_menu.clone();
                                            let copy_name = display_for_copy.clone();

                                            menu.item(
                                                PopupMenuItem::new(format!(
                                                    "Order by {orig_for_menu} ASC"
                                                ))
                                                .checked(col_sort_dir == Some(SortDirection::Asc))
                                                .on_click(move |_, _, cx| {
                                                    let _ = ge_asc.update(cx, |g, cx| {
                                                        g.set_sort(col_idx, SortDirection::Asc, cx);
                                                    });
                                                }),
                                            )
                                            .item(
                                                PopupMenuItem::new(format!(
                                                    "Order by {orig_for_menu} DESC"
                                                ))
                                                .checked(col_sort_dir == Some(SortDirection::Desc))
                                                .on_click(move |_, _, cx| {
                                                    let _ = ge_desc.update(cx, |g, cx| {
                                                        g.set_sort(
                                                            col_idx,
                                                            SortDirection::Desc,
                                                            cx,
                                                        );
                                                    });
                                                }),
                                            )
                                            .item(
                                                PopupMenuItem::new("Clear Order")
                                                    .disabled(!has_any_sort)
                                                    .on_click(move |_, _, cx| {
                                                        let _ = ge_clear.update(cx, |g, cx| {
                                                            g.clear_sort(cx);
                                                        });
                                                    }),
                                            )
                                            .separator()
                                            .item(PopupMenuItem::new("Copy Column Name").on_click(
                                                move |_, _, cx| {
                                                    cx.write_to_clipboard(
                                                        ClipboardItem::new_string(
                                                            copy_name.clone(),
                                                        ),
                                                    );
                                                },
                                            ))
                                            .item(PopupMenuItem::new("Auto-Fit Width").on_click(
                                                move |_, _, cx| {
                                                    let _ = ge_fit.update(cx, |g, cx| {
                                                        g.auto_fit_column(col_idx, cx);
                                                    });
                                                },
                                            ))
                                        }),
                                    )
                                    // Interactive 5px column resize drag handle
                                    .child(
                                        div()
                                            .id((
                                                "dg-col-resize",
                                                uuid_key(grid_id)
                                                    .wrapping_add(10_000 + col_idx as u64),
                                            ))
                                            .w(px(5.0))
                                            .h_full()
                                            .flex_shrink_0()
                                            .cursor_col_resize()
                                            .hover(move |s| s.bg(accent.opacity(0.6)))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                                    let start_x: f32 = ev.position.x.into();
                                                    let start_w = this
                                                        .col_widths
                                                        .get(col_idx)
                                                        .copied()
                                                        .unwrap_or(140.0);
                                                    this.resizing_col =
                                                        Some((col_idx, start_x, start_w));
                                                    cx.stop_propagation();
                                                }),
                                            ),
                                    )
                            })),
                    )
                    // Virtualized Body Rows
                    .child(if row_count == 0 {
                        v_flex()
                            .flex_1()
                            .items_center()
                            .justify_center()
                            .child(
                                Label::new("Query returned 0 rows")
                                    .text_xs()
                                    .text_color(muted),
                            )
                            .into_any_element()
                    } else {
                        uniform_list(
                            ("dg-rows", uuid_key(grid_id)),
                            row_count,
                            move |range, _window, cx| {
                                let theme = cx.theme();
                                let border = theme.border;
                                let muted = theme.muted_foreground;
                                let alt_bg = theme.table_even;
                                let sel_row_bg = accent.opacity(0.20);
                                let sel_cell_bg = accent.opacity(0.30);
                                let warn_color = UiTokens::warn_amber(theme);
                                let ok_color = UiTokens::ok_green(theme);
                                let danger_color = UiTokens::danger_red(theme);
                                let dirty_cell_bg = warn_color.opacity(0.18);
                                let dirty_cell_border = warn_color.opacity(0.75);
                                let inserted_row_bg = ok_color.opacity(0.14);
                                let inserted_fg = ok_color;
                                let deleted_row_bg = danger_color.opacity(0.14);
                                let deleted_fg = danger_color;
                                let mono = theme.mono_font_family.clone();

                                range
                                    .map(|row_idx| {
                                        let is_row_selected = selected_rows.contains(&row_idx);
                                        let is_primary_row = selected_row == Some(row_idx);
                                        let is_inserted = edit_buffer_for_rows
                                            .is_row_inserted(&batch_for_rows, row_idx);
                                        let is_deleted = edit_buffer_for_rows
                                            .is_row_deleted(&batch_for_rows, row_idx);
                                        let row_bg = if is_deleted {
                                            deleted_row_bg
                                        } else if is_inserted {
                                            inserted_row_bg
                                        } else if is_row_selected {
                                            sel_row_bg
                                        } else if row_idx % 2 == 1 {
                                            alt_bg
                                        } else {
                                            theme.background
                                        };
                                        let ge_gutter = grid_entity.clone();
                                        let ge_gutter_r = grid_entity.clone();
                                        let ge_ctx = grid_entity.clone();
                                        let gutter_label = if is_inserted {
                                            "+".to_string()
                                        } else if is_deleted {
                                            "-".to_string()
                                        } else {
                                            (page_offset + (row_idx as u64) + 1).to_string()
                                        };

                                        h_flex()
                                            .id(("dg-row", row_idx))
                                            .h(px(ROW_HEIGHT_PX))
                                            .w_full()
                                            .bg(row_bg)
                                            .border_b_1()
                                            .border_color(if is_row_selected {
                                                accent.opacity(0.45)
                                            } else {
                                                border.opacity(0.45)
                                            })
                                            // Row index gutter
                                            .child(
                                                h_flex()
                                                    .id(("dg-gutter", row_idx))
                                                    .w(px(GUTTER_WIDTH_PX))
                                                    .h_full()
                                                    .flex_shrink_0()
                                                    .px(px(6.0))
                                                    .items_center()
                                                    .justify_end()
                                                    .border_r_1()
                                                    .border_color(border.opacity(0.65))
                                                    .when(is_row_selected && !is_deleted && !is_inserted, |d| {
                                                        d.border_l_2().border_color(accent)
                                                    })
                                                    .bg(if is_deleted {
                                                        deleted_row_bg
                                                    } else if is_inserted {
                                                        inserted_row_bg
                                                    } else if is_row_selected {
                                                        accent.opacity(0.38)
                                                    } else {
                                                        theme.sidebar.opacity(0.55)
                                                    })
                                                    .cursor_pointer()
                                                    .on_mouse_down(
                                                        MouseButton::Right,
                                                        move |_, _, cx| {
                                                            let _ =
                                                                ge_gutter_r.update(cx, |g, _| {
                                                                    g.context_menu_col = None;
                                                                });
                                                        },
                                                    )
                                                    .on_click(move |ev: &ClickEvent, window, cx| {
                                                        let modifiers = ev.modifiers();
                                                        let _ = ge_gutter.update(cx, |g, cx| {
                                                            g.handle_row_click(
                                                                row_idx,
                                                                None,
                                                                modifiers,
                                                                window,
                                                                cx,
                                                            );
                                                        });
                                                    })
                                                    .child(
                                                        Label::new(gutter_label)
                                                            .text_xs()
                                                            .when(is_inserted, |l| {
                                                                l.font_bold()
                                                                    .text_color(inserted_fg)
                                                            })
                                                            .when(is_deleted, |l| {
                                                                l.font_bold().text_color(deleted_fg)
                                                            })
                                                            .when(!is_inserted && !is_deleted, |l| {
                                                                if is_row_selected {
                                                                    l.font_semibold()
                                                                        .text_color(theme.foreground)
                                                                } else {
                                                                    l.text_color(muted)
                                                                }
                                                            }),
                                                    ),
                                            )
                                            // Data cells
                                            .children((0..col_count).map(|col_idx| {
                                                let w = col_widths
                                                    .get(col_idx)
                                                    .copied()
                                                    .unwrap_or(140.0);
                                                let col_type = batch_for_rows
                                                    .columns
                                                    .get(col_idx)
                                                    .map(|c| c.data_type)
                                                    .unwrap_or(ColumnType::Unknown);
                                                let has_staged =
                                                    edit_buffer_for_rows.has_changes();
                                                let (is_null, is_dirty, text) = if !has_staged {
                                                    let is_null = batch_for_rows
                                                        .is_null(row_idx, col_idx);
                                                    let text = if is_null {
                                                        "[NULL]".to_string()
                                                    } else {
                                                        format_cell_for_grid(
                                                            &batch_for_rows,
                                                            row_idx,
                                                            col_idx,
                                                            thousands_sep,
                                                        )
                                                    };
                                                    (is_null, false, text)
                                                } else {
                                                    let effective_val = edit_buffer_for_rows
                                                        .effective_cell(
                                                            &batch_for_rows,
                                                            row_idx,
                                                            col_idx,
                                                        )
                                                        .unwrap_or(CellValue::Null);
                                                    let is_null = effective_val.is_null();
                                                    let is_dirty = !is_inserted
                                                        && !is_deleted
                                                        && edit_buffer_for_rows.is_cell_dirty(
                                                            &batch_for_rows,
                                                            row_idx,
                                                            col_idx,
                                                        );
                                                    let text = format_cell_value_for_grid(
                                                        &effective_val,
                                                        col_type,
                                                        thousands_sep,
                                                    );
                                                    (is_null, is_dirty, text)
                                                };
                                                let right_align =
                                                    !is_null && is_numeric_column_type(col_type);
                                                let is_cell_selected = is_primary_row
                                                    && selected_col == Some(col_idx);
                                                let is_editing_here =
                                                    editing_cell == Some((row_idx, col_idx));
                                                let ge_cell = grid_entity.clone();
                                                let ge_cell_r = grid_entity.clone();

                                                if is_editing_here {
                                                    return h_flex()
                                                        .id((
                                                            "dg-cell-edit",
                                                            row_idx
                                                                .wrapping_mul(10_000)
                                                                .wrapping_add(col_idx),
                                                        ))
                                                        .w(px(w))
                                                        .h_full()
                                                        .flex_shrink_0()
                                                        .px(px(2.0))
                                                        .items_center()
                                                        .border_1()
                                                        .border_color(accent)
                                                        .bg(theme.background)
                                                        .child(
                                                            Input::new(&inline_input)
                                                                .xsmall()
                                                                .h(px(20.0)),
                                                        )
                                                        .into_any_element();
                                                }

                                                h_flex()
                                                    .id((
                                                        "dg-cell",
                                                        row_idx
                                                            .wrapping_mul(10_000)
                                                            .wrapping_add(col_idx),
                                                    ))
                                                    .w(px(w))
                                                    .h_full()
                                                    .flex_shrink_0()
                                                    .px(px(8.0))
                                                    .items_center()
                                                    .when(right_align, |d| d.justify_end())
                                                    .border_r_1()
                                                    .border_color(border.opacity(0.45))
                                                    .when(is_dirty && !is_cell_selected, |d| {
                                                        d.bg(dirty_cell_bg)
                                                            .border_l_2()
                                                            .border_color(dirty_cell_border)
                                                    })
                                                    .when(is_cell_selected, |d| {
                                                        d.bg(if is_dirty {
                                                            dirty_cell_bg
                                                        } else {
                                                            sel_cell_bg
                                                        })
                                                        .border_1()
                                                        .border_color(if is_dirty {
                                                            dirty_cell_border
                                                        } else {
                                                            accent
                                                        })
                                                    })
                                                    .overflow_hidden()
                                                    .cursor_pointer()
                                                    .on_mouse_down(
                                                        MouseButton::Right,
                                                        move |_, _, cx| {
                                                            let _ = ge_cell_r.update(cx, |g, _| {
                                                                g.context_menu_col = Some(col_idx);
                                                            });
                                                        },
                                                    )
                                                    .on_click(move |ev: &ClickEvent, window, cx| {
                                                        let double_click = ev.click_count() >= 2;
                                                        let modifiers = ev.modifiers();
                                                        let _ = ge_cell.update(cx, |g, cx| {
                                                            if double_click {
                                                                g.begin_inline_edit(
                                                                    row_idx, col_idx, window, cx,
                                                                );
                                                            } else {
                                                                g.handle_row_click(
                                                                    row_idx,
                                                                    Some(col_idx),
                                                                    modifiers,
                                                                    window,
                                                                    cx,
                                                                );
                                                            }
                                                        });
                                                    })
                                                    .child(
                                                        Label::new(text)
                                                            .text_xs()
                                                            .font_family(mono.clone())
                                                            .when(is_null, |l| {
                                                                l.italic()
                                                                    .text_color(muted.opacity(0.85))
                                                            })
                                                            .when(is_deleted, |l| {
                                                                l.line_through()
                                                                    .text_color(deleted_fg)
                                                            })
                                                            .truncate(),
                                                    )
                                                    .into_any_element()
                                            }))
                                            .context_menu(move |menu: PopupMenu, window, menu_cx| {
                                                let focus_handle = ge_ctx
                                                    .update(menu_cx, |g, cx| {
                                                        g.ensure_row_selected_for_context_menu(
                                                            row_idx, window, cx,
                                                        );
                                                        g.focus_handle.clone()
                                                    })
                                                    .ok();
                                                let ge_adv = ge_ctx.clone();
                                                let ge_export = ge_ctx.clone();
                                                let ge_sql = ge_ctx.clone();
                                                let fh_sub = focus_handle.clone();

                                                let menu = if let Some(fh) = focus_handle {
                                                    menu.action_context(fh)
                                                } else {
                                                    menu
                                                };

                                                menu.item(
                                                    PopupMenuItem::new("Copy")
                                                        .icon(Icon::new(LucideIcon::Copy).xsmall())
                                                        .action(Box::new(CopySelection)),
                                                )
                                                .submenu_with_icon(
                                                    Some(
                                                        Icon::new(LucideIcon::CopyPlus).xsmall(),
                                                    ),
                                                    "Advanced Copy",
                                                    window,
                                                    menu_cx,
                                                    move |sub: PopupMenu, _w, _cx| {
                                                        let sub = if let Some(fh) = fh_sub.clone() {
                                                            sub.action_context(fh)
                                                        } else {
                                                            sub
                                                        };
                                                        let ge_cols = ge_adv.clone();
                                                        let ge_nums = ge_adv.clone();
                                                        let ge_csv = ge_adv.clone();
                                                        let ge_json = ge_adv.clone();
                                                        let ge_sql_fmt = ge_adv.clone();
                                                        let ge_xml = ge_adv.clone();

                                                        sub.item(
                                                            PopupMenuItem::new("Advanced copy ...")
                                                                .icon(
                                                                    Icon::new(LucideIcon::CopyPlus)
                                                                        .xsmall(),
                                                                )
                                                                .action(Box::new(OpenAdvancedCopy)),
                                                        )
                                                        .separator()
                                                        .item(
                                                            PopupMenuItem::new(
                                                                "Copy column name(s)",
                                                            )
                                                            .on_click(move |_, _, cx| {
                                                                let _ =
                                                                    ge_cols.update(cx, |g, cx| {
                                                                        g.copy_column_names(cx);
                                                                    });
                                                            }),
                                                        )
                                                        .item(
                                                            PopupMenuItem::new(
                                                                "Copy row number(s)",
                                                            )
                                                            .on_click(move |_, _, cx| {
                                                                let _ =
                                                                    ge_nums.update(cx, |g, cx| {
                                                                        g.copy_row_numbers(cx);
                                                                    });
                                                            }),
                                                        )
                                                        .separator()
                                                        .item(
                                                            PopupMenuItem::new("Copy as CSV")
                                                                .on_click(move |_, _, cx| {
                                                                    let _ = ge_csv.update(
                                                                        cx,
                                                                        |g, cx| {
                                                                            g.copy_selected_as_format(
                                                                                ExportFormat::Csv,
                                                                                cx,
                                                                            );
                                                                        },
                                                                    );
                                                                }),
                                                        )
                                                        .item(
                                                            PopupMenuItem::new("Copy as JSON")
                                                                .on_click(move |_, _, cx| {
                                                                    let _ = ge_json.update(
                                                                        cx,
                                                                        |g, cx| {
                                                                            g.copy_selected_as_format(
                                                                                ExportFormat::Json,
                                                                                cx,
                                                                            );
                                                                        },
                                                                    );
                                                                }),
                                                        )
                                                        .item(
                                                            PopupMenuItem::new("Copy as SQL")
                                                                .on_click(move |_, _, cx| {
                                                                    let _ = ge_sql_fmt.update(
                                                                        cx,
                                                                        |g, cx| {
                                                                            g.copy_selected_as_format(
                                                                                ExportFormat::SqlInsert,
                                                                                cx,
                                                                            );
                                                                        },
                                                                    );
                                                                }),
                                                        )
                                                        .item(
                                                            PopupMenuItem::new("Copy as XML")
                                                                .on_click(move |_, _, cx| {
                                                                    let _ = ge_xml.update(
                                                                        cx,
                                                                        |g, cx| {
                                                                            g.copy_selected_as_format(
                                                                                ExportFormat::Xml,
                                                                                cx,
                                                                            );
                                                                        },
                                                                    );
                                                                }),
                                                        )
                                                    },
                                                )
                                                .separator()
                                                .item(
                                                    PopupMenuItem::new("Export data")
                                                        .icon(
                                                            Icon::new(LucideIcon::Download)
                                                                .xsmall(),
                                                        )
                                                        .on_click(move |_, window, cx| {
                                                            let _ = ge_export.update(cx, |g, cx| {
                                                                g.open_export_dialog_for_selection(
                                                                    true, window, cx,
                                                                );
                                                            });
                                                        }),
                                                )
                                                .separator()
                                                .submenu_with_icon(
                                                    Some(
                                                        Icon::new(LucideIcon::FileCode).xsmall(),
                                                    ),
                                                    "Generate SQL",
                                                    window,
                                                    menu_cx,
                                                    move |mut sub: PopupMenu, _w, _cx| {
                                                        for kind in GenerateSqlKind::ALL {
                                                            let ge_item = ge_sql.clone();
                                                            sub = sub.item(
                                                                PopupMenuItem::new(
                                                                    kind.menu_label(),
                                                                )
                                                                .icon(
                                                                    Icon::new(LucideIcon::CodeXml)
                                                                        .xsmall(),
                                                                )
                                                                .on_click(move |_, window, cx| {
                                                                    let _ = ge_item.update(
                                                                        cx,
                                                                        |g, cx| {
                                                                            g.open_generate_sql_dialog(
                                                                                kind, window, cx,
                                                                            );
                                                                        },
                                                                    );
                                                                }),
                                                            );
                                                        }
                                                        sub
                                                    },
                                                )
                                            })
                                            .into_any_element()
                                    })
                                    .collect()
                            },
                        )
                        .track_scroll(&v_scroll)
                        .flex_1()
                        .size_full()
                        .into_any_element()
                    }),
                ),
            )
            // Always-visible vertical scrollbar aligned below the sticky header
            .when(row_count > 0, |wrapper| {
                wrapper.child(
                    div()
                        .absolute()
                        .top(px(HEADER_HEIGHT_PX))
                        .bottom(px(0.0))
                        .right(px(0.0))
                        .w(px(12.0))
                        .child(
                            Scrollbar::vertical(&v_scroll)
                                .id(("dg-v-scrollbar", uuid_key(grid_id)))
                                .mode(ScrollbarMode::Always),
                        ),
                )
            })
            // Always-visible horizontal scrollbar pinned at the bottom of the grid viewport
            .child(
                div()
                    .absolute()
                    .left(px(0.0))
                    .right(px(0.0))
                    .bottom(px(0.0))
                    .h(px(12.0))
                    .child(
                        Scrollbar::horizontal(&h_scroll)
                            .id(("dg-h-scrollbar", uuid_key(grid_id)))
                            .mode(ScrollbarMode::Always),
                    ),
            )
    }

    fn render_text_mode(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let mono = theme.mono_font_family.clone();
        let batch = self.batch.clone();
        let thousands_sep = self.thousands_sep;

        if batch.columns.is_empty() {
            return v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .child(Label::new("No columns to display").text_xs().text_color(muted))
                .into_any_element();
        }

        let widths = Arc::new(compute_text_column_widths(&batch, 200, 48, thousands_sep));
        let right_align: Arc<Vec<bool>> = Arc::new(
            batch
                .columns
                .iter()
                .map(|c| is_numeric_column_type(c.data_type))
                .collect(),
        );
        let sep_line: SharedString = format_aligned_text_separator(&widths).into();
        let header_cells: Vec<String> = batch.columns.iter().map(|c| c.name.to_string()).collect();
        let header_line: SharedString =
            format_aligned_text_line(&header_cells, &widths, &vec![false; widths.len()]).into();

        // Total virtualized lines: 0=sep, 1=header, 2=sep, 3..3+rows=data, last=sep
        let total_lines = batch.row_count + 4;
        let col_count = batch.columns.len();

        div()
            .id(("dg-text-scroll-x", uuid_key(self.grid_id)))
            .flex_1()
            .min_w_0()
            .h_full()
            .p(px(6.0))
            .overflow_x_scroll()
            .restrict_scroll_to_axis()
            .child(
                uniform_list(
                    ("dg-text-lines", uuid_key(self.grid_id)),
                    total_lines,
                    move |range, _window, cx| {
                        let fg = cx.theme().foreground;
                        let muted = cx.theme().muted_foreground;
                        range
                            .map(|line_idx| {
                                let (line_text, is_chrome): (SharedString, bool) = match line_idx {
                                    0 | 2 => (sep_line.clone(), true),
                                    1 => (header_line.clone(), true),
                                    idx if idx == total_lines - 1 => (sep_line.clone(), true),
                                    idx => {
                                        let row = idx - 3;
                                        let cells: Vec<String> = (0..col_count)
                                            .map(|c| {
                                                format_cell_for_grid(&batch, row, c, thousands_sep)
                                            })
                                            .collect();
                                        (
                                            format_aligned_text_line(&cells, &widths, &right_align)
                                                .into(),
                                            false,
                                        )
                                    }
                                };
                                div()
                                    .h(px(20.0))
                                    .flex()
                                    .items_center()
                                    .child(
                                        Label::new(line_text)
                                            .text_xs()
                                            .font_family(mono.clone())
                                            .text_color(if is_chrome { muted } else { fg }),
                                    )
                                    .into_any_element()
                            })
                            .collect()
                    },
                )
                .size_full(),
            )
            .into_any_element()
    }

    fn render_record_mode(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let row_count = self.edit_buffer.total_display_rows(&self.batch);
        let col_count = self.batch.columns.len();

        if row_count == 0 || col_count == 0 {
            return v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .child(Label::new("No row selected").text_xs().text_color(muted))
                .into_any_element();
        }

        let active_row = self.selected_row.unwrap_or(0).min(row_count - 1);
        let selected_col = self.selected_col;
        let batch = self.batch.clone();
        let edit_buffer = self.edit_buffer.clone();
        let thousands_sep = self.thousands_sep;
        let display_row_num = self.page_offset + (active_row as u64) + 1;
        let grid_entity = cx.entity().downgrade();

        v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            // Record Navigation Bar
            .child(
                h_flex()
                    .h(px(28.0))
                    .px(px(8.0))
                    .gap(px(6.0))
                    .items_center()
                    .border_b_1()
                    .border_color(border)
                    .bg(theme.sidebar)
                    .child(
                        Label::new(format!(
                            "Record #{display_row_num} (row {} of {row_count} in current page)",
                            active_row + 1
                        ))
                        .text_xs()
                        .font_semibold(),
                    )
                    .child(
                        h_flex()
                            .ml_auto()
                            .gap(px(4.0))
                            .child(
                                Button::new(("rec-prev", uuid_key(self.grid_id)))
                                    .xsmall()
                                    .ghost()
                                    .disabled(active_row == 0)
                                    .label("Prev Row")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(r) = this.selected_row
                                            && r > 0
                                        {
                                            this.selected_row = Some(r - 1);
                                            this.inspector_needs_sync = true;
                                            cx.notify();
                                        }
                                    })),
                            )
                            .child(
                                Button::new(("rec-next", uuid_key(self.grid_id)))
                                    .xsmall()
                                    .ghost()
                                    .disabled(active_row + 1 >= row_count)
                                    .label("Next Row")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let cur = this.selected_row.unwrap_or(0);
                                        let total = this.edit_buffer.total_display_rows(&this.batch);
                                        if cur + 1 < total {
                                            this.selected_row = Some(cur + 1);
                                            this.inspector_needs_sync = true;
                                            cx.notify();
                                        }
                                    })),
                            ),
                    ),
            )
            // Column | Value Header
            .child(
                h_flex()
                    .h(px(26.0))
                    .w_full()
                    .border_b_1()
                    .border_color(border)
                    .bg(theme.sidebar.opacity(0.6))
                    .child(
                        h_flex()
                            .w(px(240.0))
                            .h_full()
                            .px(px(8.0))
                            .items_center()
                            .border_r_1()
                            .border_color(border)
                            .child(Label::new("Column").text_xs().font_semibold()),
                    )
                    .child(
                        h_flex()
                            .w(px(120.0))
                            .h_full()
                            .px(px(8.0))
                            .items_center()
                            .border_r_1()
                            .border_color(border)
                            .child(Label::new("Type").text_xs().font_semibold()),
                    )
                    .child(
                        h_flex()
                            .flex_1()
                            .h_full()
                            .px(px(8.0))
                            .items_center()
                            .child(Label::new("Value").text_xs().font_semibold()),
                    ),
            )
            // Virtualized Key-Value Rows
            .child(
                uniform_list(
                    ("dg-record-rows", uuid_key(self.grid_id)),
                    col_count,
                    move |range, _window, cx| {
                        let theme = cx.theme();
                        let border = theme.border;
                        let muted = theme.muted_foreground;
                        let alt_bg = theme.table_even;
                        let accent = UiTokens::accent_blue(theme);
                        let dirty_bg = UiTokens::warn_amber(theme).opacity(0.16);
                        let mono = theme.mono_font_family.clone();

                        range
                            .map(|col_idx| {
                                let col: &ColumnMeta = &batch.columns[col_idx];
                                let cell_val = edit_buffer
                                    .effective_cell(&batch, active_row, col_idx)
                                    .unwrap_or(CellValue::Null);
                                let is_null = cell_val.is_null();
                                let is_dirty = edit_buffer.is_cell_dirty(&batch, active_row, col_idx);
                                let is_selected = selected_col == Some(col_idx);
                                let val_text = format_cell_value_for_grid(
                                    &cell_val,
                                    col.data_type,
                                    thousands_sep,
                                );
                                let raw_copy = if is_null {
                                    String::new()
                                } else {
                                    cell_val.to_display_string().to_string()
                                };
                                let ge = grid_entity.clone();

                                h_flex()
                                    .id(("dg-rec-row", col_idx))
                                    .h(px(26.0))
                                    .w_full()
                                    .cursor_pointer()
                                    .bg(if is_selected {
                                        accent.opacity(0.18)
                                    } else if is_dirty {
                                        dirty_bg
                                    } else if col_idx % 2 == 1 {
                                        alt_bg
                                    } else {
                                        theme.background
                                    })
                                    .border_b_1()
                                    .border_color(border.opacity(0.45))
                                    .on_click(move |_, window, cx| {
                                        let _ = ge.update(cx, |g, cx| {
                                            g.select_cell(active_row, Some(col_idx), window, cx);
                                        });
                                    })
                                    // Column name + PK/type
                                    .child(
                                        h_flex()
                                            .w(px(240.0))
                                            .h_full()
                                            .px(px(8.0))
                                            .gap(px(5.0))
                                            .items_center()
                                            .border_r_1()
                                            .border_color(border.opacity(0.6))
                                            .overflow_hidden()
                                            .child(render_column_type_badge(col.data_type, theme))
                                            .when(col.is_primary_key, |r| {
                                                r.child(
                                                    Icon::new(LucideIcon::KeyRound)
                                                        .xsmall()
                                                        .text_color(UiTokens::pk_gold(theme)),
                                                )
                                            })
                                            .child(
                                                Label::new(col.name.to_string())
                                                    .text_xs()
                                                    .font_medium()
                                                    .truncate(),
                                            ),
                                    )
                                    // Raw type
                                    .child(
                                        h_flex()
                                            .w(px(120.0))
                                            .h_full()
                                            .px(px(8.0))
                                            .items_center()
                                            .border_r_1()
                                            .border_color(border.opacity(0.6))
                                            .overflow_hidden()
                                            .child(
                                                Label::new(col.raw_type_name.to_string())
                                                    .text_xs()
                                                    .text_color(muted)
                                                    .truncate(),
                                            ),
                                    )
                                    // Value + copy button
                                    .child(
                                        h_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .h_full()
                                            .px(px(8.0))
                                            .gap(px(6.0))
                                            .items_center()
                                            .overflow_hidden()
                                            .child(
                                                Label::new(val_text)
                                                    .flex_1()
                                                    .text_xs()
                                                    .font_family(mono.clone())
                                                    .when(is_null, |l| l.italic().text_color(muted))
                                                    .truncate(),
                                            )
                                            .child(
                                                Button::new(("rec-copy", col_idx))
                                                    .xsmall()
                                                    .ghost()
                                                    .icon(Icon::new(LucideIcon::Copy).xsmall())
                                                    .tooltip("Copy Value")
                                                    .on_click(move |_, _, cx| {
                                                        cx.write_to_clipboard(
                                                            ClipboardItem::new_string(
                                                                raw_copy.clone(),
                                                            ),
                                                        );
                                                    }),
                                            ),
                                    )
                                    .into_any_element()
                            })
                            .collect()
                    },
                )
                .flex_1()
                .size_full(),
            )
            .into_any_element()
    }

    fn render_bottom_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let is_loading = self.is_loading;

        let editability = self.editability(cx);
        let is_editable = editability.is_editable();
        let ro_tooltip = editability
            .read_only_tooltip()
            .unwrap_or_else(|| "Inline editing enabled".to_string());
        let has_changes = self.edit_buffer.has_changes();
        let summary = self.edit_buffer.summary();
        let has_row = self.selected_row.is_some();
        let has_cell = self.selected_row.is_some() && self.selected_col.is_some();

        let range_label: SharedString = if self.batch.row_count == 0 {
            "0 rows".into()
        } else {
            let start = self.page_offset + 1;
            let end = self.page_offset + self.batch.row_count as u64;
            format!("{start}–{end}").into()
        };

        let telemetry = format_grid_telemetry(&self.batch, self.fetched_at);

        h_flex()
            .h(px(30.0))
            .px(px(6.0))
            .gap(px(4.0))
            .items_center()
            .overflow_hidden()
            .border_t_1()
            .border_color(border)
            .bg(theme.sidebar)
            // Inline Editing Controls: Add / Duplicate / Delete / Save / Cancel
            .child(
                Button::new(("dg-add-row", uuid_key(self.grid_id)))
                    .xsmall()
                    .ghost()
                    .disabled(is_loading || !is_editable)
                    .icon(Icon::new(LucideIcon::Plus).xsmall())
                    .tooltip(if is_editable {
                        "Add Row (+)"
                    } else {
                        &ro_tooltip
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.add_new_row(cx);
                    })),
            )
            .child(
                Button::new(("dg-dup-row", uuid_key(self.grid_id)))
                    .xsmall()
                    .ghost()
                    .disabled(is_loading || !is_editable || !has_row)
                    .icon(Icon::new(LucideIcon::CopyPlus).xsmall())
                    .tooltip(if is_editable {
                        "Duplicate Selected Row"
                    } else {
                        &ro_tooltip
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.duplicate_selected_row(cx);
                    })),
            )
            .child(
                Button::new(("dg-del-row", uuid_key(self.grid_id)))
                    .xsmall()
                    .ghost()
                    .disabled(is_loading || !is_editable || !has_row)
                    .icon(Icon::new(LucideIcon::Minus).xsmall())
                    .tooltip(if is_editable {
                        "Delete / Restore Selected Row (-)"
                    } else {
                        &ro_tooltip
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggle_delete_selected_row(cx);
                    })),
            )
            .child(
                Button::new(("dg-set-null", uuid_key(self.grid_id)))
                    .xsmall()
                    .ghost()
                    .disabled(is_loading || !is_editable || !has_cell)
                    .label("NULL")
                    .tooltip(if is_editable {
                        "Set Selected Cell to NULL"
                    } else {
                        &ro_tooltip
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_selected_cell_null(cx);
                    })),
            )
            .child(
                Button::new(("dg-save", uuid_key(self.grid_id)))
                    .xsmall()
                    .when(has_changes, |b| b.primary())
                    .when(!has_changes, |b| b.ghost())
                    .disabled(is_loading || !is_editable || !has_changes)
                    .icon(Icon::new(LucideIcon::Save).xsmall())
                    .label(if has_changes {
                        format!("Save ({})", summary.total_statements())
                    } else {
                        "Save".to_string()
                    })
                    .tooltip(if is_editable {
                        "Preview SQL & Persist Changes"
                    } else {
                        &ro_tooltip
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_sql_preview(window, cx);
                    })),
            )
            .child(
                Button::new(("dg-cancel-edits", uuid_key(self.grid_id)))
                    .xsmall()
                    .ghost()
                    .disabled(is_loading || !has_changes)
                    .icon(Icon::new(LucideIcon::Undo2).xsmall())
                    .label("Cancel")
                    .tooltip("Discard all staged edits")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.discard_all_edits(cx);
                    })),
            )
            .when(!is_editable, |bar| {
                bar.child(
                    Button::new(("dg-ro-badge", uuid_key(self.grid_id)))
                        .xsmall()
                        .ghost()
                        .icon(Icon::new(LucideIcon::Lock).xsmall().text_color(muted))
                        .tooltip(ro_tooltip.clone()),
                )
            })
            .child(div().w(px(1.0)).h(px(16.0)).bg(border).mx(px(2.0)))
            // Refresh / Cancel
            .child(if is_loading {
                Button::new(("dg-cancel", uuid_key(self.grid_id)))
                    .xsmall()
                    .danger()
                    .icon(Icon::new(LucideIcon::Square).xsmall())
                    .label("Stop")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.cancel_requery(cx);
                    }))
                    .into_any_element()
            } else {
                Button::new(("dg-refresh", uuid_key(self.grid_id)))
                    .xsmall()
                    .ghost()
                    .icon(Icon::new(LucideIcon::RefreshCw).xsmall())
                    .tooltip("Refresh Grid (F5)")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.requery(cx);
                    }))
                    .into_any_element()
            })
            .child(div().w(px(1.0)).h(px(16.0)).bg(border).mx(px(2.0)))
            // Pagination: First / Prev / Range / Next / Fetch All
            .child(
                Button::new(("dg-first", uuid_key(self.grid_id)))
                    .xsmall()
                    .ghost()
                    .disabled(is_loading || (self.page_offset == 0 && !self.fetch_all_active))
                    .label("|<")
                    .tooltip("First Page")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.goto_first_page(cx);
                    })),
            )
            .child(
                Button::new(("dg-prev", uuid_key(self.grid_id)))
                    .xsmall()
                    .ghost()
                    .disabled(is_loading || self.page_offset == 0)
                    .label("<")
                    .tooltip("Previous Page")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.goto_prev_page(cx);
                    })),
            )
            .child(
                Label::new(range_label)
                    .px(px(4.0))
                    .text_xs()
                    .text_color(muted),
            )
            .child(
                Button::new(("dg-next", uuid_key(self.grid_id)))
                    .xsmall()
                    .ghost()
                    .disabled(is_loading || !self.batch.has_more)
                    .label(">")
                    .tooltip("Next Page")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.goto_next_page(cx);
                    })),
            )
            .child(
                Button::new(("dg-fetch-all", uuid_key(self.grid_id)))
                    .xsmall()
                    .ghost()
                    .disabled(is_loading || !self.batch.has_more)
                    .label("Fetch All")
                    .tooltip("Fetch All Rows (up to 100,000)")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.trigger_fetch_all(cx);
                    })),
            )
            .child(div().w(px(1.0)).h(px(16.0)).bg(border).mx(px(2.0)))
            // Editable Fetch Size
            .child(Label::new("Size:").text_xs().text_color(muted))
            .child(
                div()
                    .w(px(58.0))
                    .child(Input::new(&self.fetch_size_input).xsmall()),
            )
            .child(div().w(px(1.0)).h(px(16.0)).bg(border).mx(px(2.0)))
            // Thousands Separator Toggle
            .child(
                Button::new(("dg-thousands", uuid_key(self.grid_id)))
                    .xsmall()
                    .when(self.thousands_sep, |b| b.outline())
                    .when(!self.thousands_sep, |b| b.ghost())
                    .label("1,234")
                    .tooltip("Toggle thousands separators for numeric columns")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.thousands_sep = !this.thousands_sep;
                        cx.notify();
                    })),
            )
            // Copy Selection
            .child(
                Button::new(("dg-copy", uuid_key(self.grid_id)))
                    .xsmall()
                    .ghost()
                    .disabled(self.selected_row.is_none())
                    .icon(Icon::new(LucideIcon::Copy).xsmall())
                    .tooltip("Copy Selected Cell / Row as CSV (Ctrl+C)")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.copy_selection_to_clipboard(cx);
                    })),
            )
            // Export Data Dialog
            .child(
                Button::new(("dg-export", uuid_key(self.grid_id)))
                    .xsmall()
                    .ghost()
                    .icon(Icon::new(LucideIcon::Download).xsmall())
                    .label("Export")
                    .tooltip("Export Result Set (CSV, JSON, SQL INSERT, XML, TSV)")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_export_dialog_for_selection(false, window, cx);
                    })),
            )
            .when(self.selected_rows.len() > 1, |bar| {
                let accent = UiTokens::accent_blue(theme);
                bar.child(
                    div()
                        .px(px(6.0))
                        .py(px(1.0))
                        .rounded(px(3.0))
                        .bg(accent.opacity(0.18))
                        .child(
                            Label::new(format!("{} selected", self.selected_rows.len()))
                                .text_xs()
                                .font_semibold()
                                .text_color(accent),
                        ),
                )
            })
            // Value Inspector Panel Toggle
            .child(
                Button::new(("dg-inspector-toggle", uuid_key(self.grid_id)))
                    .xsmall()
                    .when(self.inspector_open, |b| b.outline())
                    .when(!self.inspector_open, |b| b.ghost())
                    .icon(Icon::new(LucideIcon::PanelRight).xsmall())
                    .label("Value")
                    .tooltip("Toggle Value Inspector Panel")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.inspector_open = !this.inspector_open;
                        if this.inspector_open {
                            this.inspector_needs_sync = true;
                        }
                        cx.notify();
                    })),
            )
            // Loading spinner or DBeaver telemetry
            .child(
                h_flex()
                    .ml_auto()
                    .min_w_0()
                    .overflow_hidden()
                    .items_center()
                    .gap(px(6.0))
                    .when(is_loading, |r| {
                        r.child(Spinner::new().xsmall())
                            .child(Label::new("Fetching...").text_xs().text_color(muted))
                    })
                    .when(!is_loading, |r| {
                        r.child(Label::new(telemetry).text_xs().text_color(muted).truncate())
                    }),
            )
    }
}

fn render_column_type_badge(col_type: ColumnType, theme: &gpui_kit::component::theme::Theme) -> AnyElement {
    let muted = theme.muted_foreground;
    match col_type {
        ColumnType::Integer | ColumnType::Float | ColumnType::Decimal => Label::new("123")
            .text_xs()
            .font_semibold()
            .text_color(UiTokens::type_num(theme))
            .into_any_element(),
        ColumnType::Date | ColumnType::Time | ColumnType::DateTime | ColumnType::Timestamp => {
            Icon::new(LucideIcon::Clock)
                .xsmall()
                .text_color(UiTokens::type_date(theme))
                .into_any_element()
        }
        ColumnType::Json => Label::new("{}")
            .text_xs()
            .font_semibold()
            .text_color(UiTokens::type_json(theme))
            .into_any_element(),
        ColumnType::Binary => Label::new("01")
            .text_xs()
            .font_semibold()
            .text_color(UiTokens::type_bin(theme))
            .into_any_element(),
        ColumnType::Boolean => Label::new("TF")
            .text_xs()
            .font_semibold()
            .text_color(UiTokens::type_bool(theme))
            .into_any_element(),
        ColumnType::Text | ColumnType::Uuid | ColumnType::Unknown => Label::new("AZ")
            .text_xs()
            .font_semibold()
            .text_color(muted)
            .into_any_element(),
    }
}

impl Render for DataGridView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.inspector_needs_sync && self.inspector_open {
            self.sync_value_inspector(window, cx);
        }

        let theme = cx.theme();
        let bg = theme.background;
        let border = theme.border;
        let sidebar = theme.sidebar;
        let accent = UiTokens::accent_blue(theme);
        let danger = UiTokens::danger_red(theme);
        let err_msg = self.last_error.clone();
        let inspector_open = self.inspector_open;
        let inspector_width = self.inspector_width;

        let body: AnyElement = match self.view_mode {
            GridViewMode::Grid => self.render_grid_mode(cx).into_any_element(),
            GridViewMode::Text => self.render_text_mode(cx).into_any_element(),
            GridViewMode::Record => self.render_record_mode(cx).into_any_element(),
        };

        v_flex()
            .key_context(DATA_GRID_KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &CopySelection, _, cx| {
                this.copy_selection_to_clipboard(cx);
            }))
            .on_action(cx.listener(|this, _: &OpenAdvancedCopy, window, cx| {
                this.open_export_dialog_for_selection(true, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectAllRows, _, cx| {
                this.select_all_rows(cx);
            }))
            .on_action(cx.listener(|this, _: &MoveUp, _, cx| {
                this.move_selection(-1, 0, cx);
            }))
            .on_action(cx.listener(|this, _: &MoveDown, _, cx| {
                this.move_selection(1, 0, cx);
            }))
            .on_action(cx.listener(|this, _: &ExtendSelectionUp, _, cx| {
                this.extend_selection_vertical(-1, cx);
            }))
            .on_action(cx.listener(|this, _: &ExtendSelectionDown, _, cx| {
                this.extend_selection_vertical(1, cx);
            }))
            .on_action(cx.listener(|this, _: &MoveLeft, _, cx| {
                this.move_selection(0, -1, cx);
            }))
            .on_action(cx.listener(|this, _: &MoveRight, _, cx| {
                this.move_selection(0, 1, cx);
            }))
            .on_action(cx.listener(|this, _: &RefreshGrid, _, cx| {
                this.requery(cx);
            }))
            .on_action(cx.listener(|this, _: &StartInlineEdit, window, cx| {
                if let (Some(r), Some(c)) = (this.selected_row, this.selected_col) {
                    this.begin_inline_edit(r, c, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &CancelInlineEdit, window, cx| {
                this.cancel_inline_edit(window, cx);
            }))
            .on_action(cx.listener(|this, _: &TriggerFilterAutocomplete, window, cx| {
                this.trigger_filter_autocomplete(window, cx);
            }))
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                if let Some((col_idx, start_x, start_w)) = this.resizing_col {
                    let cur_x: f32 = ev.position.x.into();
                    let next_w = (start_w + (cur_x - start_x)).clamp(64.0, 640.0);
                    if let Some(slot) = Arc::make_mut(&mut this.col_widths).get_mut(col_idx) {
                        *slot = next_w;
                        cx.notify();
                    }
                } else if let Some((start_x, start_w)) = this.resizing_inspector {
                    let cur_x: f32 = ev.position.x.into();
                    this.inspector_width = (start_w + (start_x - cur_x)).clamp(200.0, 680.0);
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    let changed = this.resizing_col.take().is_some()
                        || this.resizing_inspector.take().is_some();
                    if changed {
                        cx.notify();
                    }
                }),
            )
            .size_full()
            .bg(bg)
            // Top SQL Filter Bar
            .child(self.render_filter_bar(cx))
            // Optional inline error strip (preserves current grid data on bad filter/sort)
            .when_some(err_msg, |col, msg| {
                col.child(
                    h_flex()
                        .px(px(8.0))
                        .py(px(4.0))
                        .gap(px(6.0))
                        .items_center()
                        .border_b_1()
                        .border_color(danger.opacity(0.5))
                        .bg(danger.opacity(0.10))
                        .child(Icon::new(LucideIcon::CircleAlert).xsmall().text_color(danger))
                        .child(
                            Label::new(msg)
                                .flex_1()
                                .text_xs()
                                .text_color(danger)
                                .truncate(),
                        )
                        .child(
                            Button::new(("dg-err-dismiss", uuid_key(self.grid_id)))
                                .xsmall()
                                .ghost()
                                .icon(Icon::new(LucideIcon::X).xsmall())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.last_error = None;
                                    cx.notify();
                                })),
                        ),
                )
            })
            // Center: Left vertical mode switcher + Active view mode + Collapsible Value Inspector
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .size_full()
                    .overflow_hidden()
                    .child(self.render_mode_switcher(cx))
                    .child(body)
                    .when(inspector_open, |row| {
                        row.child(
                            // Resizable splitter handle
                            div()
                                .id(("dg-inspector-split", uuid_key(self.grid_id)))
                                .w(px(5.0))
                                .h_full()
                                .flex_shrink_0()
                                .cursor_col_resize()
                                .hover(move |s| s.bg(accent.opacity(0.55)))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                                        let start_x: f32 = ev.position.x.into();
                                        this.resizing_inspector =
                                            Some((start_x, this.inspector_width));
                                        cx.stop_propagation();
                                    }),
                                ),
                        )
                        .child(
                            div()
                                .w(px(inspector_width))
                                .h_full()
                                .flex_shrink_0()
                                .overflow_hidden()
                                .child(self.inspector_view.clone()),
                        )
                    })
                    .when(!inspector_open, |row| {
                        row.child(
                            v_flex()
                                .w(px(26.0))
                                .h_full()
                                .flex_shrink_0()
                                .py(px(4.0))
                                .items_center()
                                .border_l_1()
                                .border_color(border)
                                .bg(sidebar)
                                .child(
                                    Button::new(("dg-inspector-expand", uuid_key(self.grid_id)))
                                        .xsmall()
                                        .ghost()
                                        .icon(Icon::new(LucideIcon::PanelRightOpen).xsmall())
                                        .tooltip("Expand Value Panel")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.inspector_open = true;
                                            this.inspector_needs_sync = true;
                                            cx.notify();
                                        })),
                                ),
                        )
                    }),
            )
            // Bottom Toolbar (Edit Actions, Refresh, Pagination, Fetch Size, Export, Value Toggle, Telemetry)
            .child(self.render_bottom_toolbar(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::{compute_initial_column_widths, format_grid_telemetry};
    use chrono::Local;
    use rbeaver_core::{CellValue, ColumnMeta, ColumnType, ResultBatch};

    #[test]
    fn formats_dbeaver_style_telemetry() {
        let cols = vec![ColumnMeta::simple("id", ColumnType::Integer, "INT")];
        let mut batch = ResultBatch::new(cols, 2);
        batch.push_row(vec![CellValue::Int(1)]).unwrap();
        batch.execution_time_ms = 188;
        batch.fetch_time_ms = 1;

        let formatted = format_grid_telemetry(&batch, Local::now());
        assert!(formatted.starts_with("1 row(s) fetched - 0.189s (0.001s fetch), on "));
        assert!(formatted.contains(" at "));
    }

    #[test]
    fn computes_bounded_initial_column_widths() {
        let cols = vec![
            ColumnMeta::simple("id", ColumnType::Integer, "BIGINT"),
            ColumnMeta::simple("bio", ColumnType::Text, "TEXT"),
        ];
        let mut batch = ResultBatch::new(cols, 1);
        batch
            .push_row(vec![
                CellValue::Int(123456),
                CellValue::Text("a".repeat(200).into()),
            ])
            .unwrap();

        let widths = compute_initial_column_widths(&batch);
        assert_eq!(widths.len(), 2);
        assert!(widths[0] >= 104.0 && widths[0] <= 320.0);
        assert!((widths[1] - 320.0).abs() < f32::EPSILON);
    }
}
