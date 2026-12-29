//! GPUI `CompletionProvider` & `HoverProvider` adapter bridging `rbeaver-core`'s
//! pure-Rust SQL IntelliSense engine and lazy `MetadataCatalogCache` into
//! `gpui-component`'s `EditorState` (SQL Editor + Data Grid SQL Filter Bar).

use std::ops::Range;
use std::rc::Rc;
use std::sync::{Arc, RwLock};

use gpui_kit::component::input::{
    CompletionProvider, EditorState, HoverProvider, Rope, RopeExt as _,
};
use gpui_kit::*;
use lsp_types::{
    CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse, CompletionTextEdit,
    Documentation, Hover, HoverContents, MarkupContent, MarkupKind, Position, TextEdit,
};
use rbeaver_core::{
    CompletionCandidate, CompletionKind, CompletionRequest, CompletionResult, DatabaseSession,
    EngineKind, FilterColumnHint, KeywordCaseMode, LazyFetchHint, MetadataCatalogCache,
    complete_sql, hover_sql,
};
use uuid::Uuid;

use crate::state::AppState;
use crate::tokio_bridge::TokioBridge;

/// Shared mutable binding describing the active SQL editor or Data Grid filter bar context.
#[derive(Debug, Clone)]
pub struct SqlCompletionBinding {
    pub connection_id: Option<Uuid>,
    pub engine: EngineKind,
    pub active_database: Option<String>,
    pub case_mode: KeywordCaseMode,
    pub filter_mode: bool,
    pub filter_columns: Vec<FilterColumnHint>,
}

impl Default for SqlCompletionBinding {
    fn default() -> Self {
        Self {
            connection_id: None,
            engine: EngineKind::PostgreSql,
            active_database: None,
            case_mode: KeywordCaseMode::MatchTyped,
            filter_mode: false,
            filter_columns: Vec::new(),
        }
    }
}

/// GPUI `CompletionProvider` + `HoverProvider` backed by `rbeaver_core::completion`
/// and `MetadataCatalogCache` with non-blocking lazy metadata fetches via `TokioBridge`.
#[derive(Clone)]
pub struct SqlCompletionProvider {
    app_state: WeakEntity<AppState>,
    catalog_cache: Arc<RwLock<MetadataCatalogCache>>,
    binding: Arc<RwLock<SqlCompletionBinding>>,
}

impl SqlCompletionProvider {
    pub fn new(
        app_state: WeakEntity<AppState>,
        catalog_cache: Arc<RwLock<MetadataCatalogCache>>,
        binding: Arc<RwLock<SqlCompletionBinding>>,
    ) -> Self {
        Self {
            app_state,
            catalog_cache,
            binding,
        }
    }

    pub fn binding(&self) -> &Arc<RwLock<SqlCompletionBinding>> {
        &self.binding
    }

    fn resolve_session(&self, connection_id: Option<Uuid>, cx: &App) -> Option<Arc<dyn DatabaseSession>> {
        let conn_id = connection_id?;
        let app_state = self.app_state.upgrade()?;
        app_state
            .read(cx)
            .sessions
            .get(&conn_id)
            .filter(|s| !s.session.is_closed())
            .map(|s| s.session.clone())
    }

    /// Runs `complete_sql`, lazily fetching any missing metadata on `TokioBridge` if a live
    /// session is connected, and returns the final [`CompletionResult`].
    pub fn compute_completions_task(
        &self,
        sql: String,
        offset: usize,
        cx: &App,
    ) -> Task<CompletionResult> {
        let binding = self
            .binding
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();
        let cache = self.catalog_cache.clone();
        let session = self.resolve_session(binding.connection_id, cx);

        // Fast-path synchronous check under read lock (< 1ms).
        let initial = run_completion_with_cache(&sql, offset, &binding, &cache);
        if initial.lazy_fetches.is_empty() || session.is_none() || binding.connection_id.is_none() {
            return Task::ready(initial);
        }

        let conn_id = binding.connection_id.unwrap();
        let session = session.unwrap();
        let hints = initial.lazy_fetches.clone();

        let rx = TokioBridge::spawn(async move {
            fetch_lazy_hints(conn_id, &session, &hints, &cache).await;
            run_completion_with_cache(&sql, offset, &binding, &cache)
        });

        cx.background_spawn(async move { rx.await.unwrap_or(initial) })
    }
}

impl CompletionProvider for SqlCompletionProvider {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        _trigger: CompletionContext,
        _window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<CompletionResponse>> {
        let sql = text.to_string();
        let rope_clone = text.clone();
        let task = self.compute_completions_task(sql, offset, cx);

        cx.background_spawn(async move {
            let result = task.await;
            let items = candidates_to_lsp_items(&rope_clone, &result);
            Ok(CompletionResponse::Array(items))
        })
    }

    fn is_completion_trigger(&self, offset: usize, new_text: &str, _cx: &mut App) -> bool {
        if new_text == "." {
            return true;
        }
        if new_text == ":" && offset > 0 {
            if let Ok(b) = self.binding.read() {
                return b.engine == EngineKind::PostgreSql;
            }
        }
        false
    }
}

impl HoverProvider for SqlCompletionProvider {
    fn hover(
        &self,
        text: &Rope,
        offset: usize,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Task<Result<Option<Hover>>> {
        let binding = self
            .binding
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();
        let sql = text.to_string();
        let Ok(guard) = self.catalog_cache.read() else {
            return Task::ready(Ok(None));
        };
        let cat = binding.connection_id.and_then(|id| guard.get(id));

        let hover = hover_sql(
            &sql,
            offset,
            binding.engine,
            binding.active_database.as_deref(),
            cat,
        )
        .map(|info| Hover {
            contents: HoverContents::Markup(MarkupContent {
                kind: MarkupKind::Markdown,
                value: info.markdown,
            }),
            range: Some(byte_range_to_lsp_range(text, &info.range)),
        });

        Task::ready(Ok(hover))
    }
}

/// Triggers DBeaver/DataGrip-style `Ctrl+Space` autocomplete on an [`EditorState`]:
/// - Lazily fetches any missing metadata off the UI thread.
/// - If exactly **1** candidate matches (e.g. `SELE` -> `SELECT`), immediately applies its
///   `TextEdit` without opening the popup menu!
/// - If **> 1** candidates match, opens the caret-anchored ranked completion popup.
pub fn trigger_smart_autocomplete(
    editor_state: Entity<EditorState>,
    provider: Rc<SqlCompletionProvider>,
    window: &mut Window,
    cx: &mut App,
) {
    let (sql, offset, rope) = {
        let state = editor_state.read(cx);
        (state.value().to_string(), state.cursor(), state.text().clone())
    };

    let task = provider.compute_completions_task(sql, offset, cx);
    window
        .spawn(cx, async move |cx| {
            let result = task.await;
            if result.items.is_empty() {
                return;
            }

            if result.items.len() == 1 {
                let candidate = &result.items[0];
                let edit = TextEdit {
                    range: byte_range_to_lsp_range(&rope, &result.replace_range),
                    new_text: candidate.insert_text.clone(),
                };
                let _ = editor_state.update_in(cx, |editor, window, cx| {
                    if editor.cursor() == offset {
                        editor.apply_lsp_edits(&vec![edit], window, cx);
                        cx.notify();
                    }
                });
            } else {
                let _ = editor_state.update_in(cx, |editor, window, cx| {
                    if editor.cursor() == offset {
                        editor.show_completions(window, cx);
                    }
                });
            }
        })
        .detach();
}

fn run_completion_with_cache(
    sql: &str,
    offset: usize,
    binding: &SqlCompletionBinding,
    cache: &Arc<RwLock<MetadataCatalogCache>>,
) -> CompletionResult {
    let guard = cache.read().ok();
    let cat = guard
        .as_ref()
        .and_then(|g| binding.connection_id.and_then(|id| g.get(id)));
    let mut req = CompletionRequest::new(sql, offset, binding.engine);
    req.active_database = binding.active_database.as_deref();
    req.catalog = cat;
    req.case_mode = binding.case_mode;
    req.filter_mode = binding.filter_mode;
    req.filter_columns = &binding.filter_columns;
    complete_sql(&req)
}

async fn fetch_lazy_hints(
    conn_id: Uuid,
    session: &Arc<dyn DatabaseSession>,
    hints: &[LazyFetchHint],
    cache: &Arc<RwLock<MetadataCatalogCache>>,
) {
    for hint in hints {
        match hint {
            LazyFetchHint::Databases => {
                if let Ok(dbs) = session.list_databases().await
                    && let Ok(mut guard) = cache.write()
                {
                    guard.get_or_create(conn_id).set_databases(dbs);
                }
            }
            LazyFetchHint::TablesAndViews { database } => {
                let (tables_res, views_res) =
                    tokio::join!(session.list_tables(database), session.list_views(database));
                if let Ok(mut guard) = cache.write() {
                    let cat = guard.get_or_create(conn_id);
                    if let Ok(tables) = tables_res {
                        cat.set_tables(database, tables);
                    }
                    if let Ok(views) = views_res {
                        cat.set_views(database, views);
                    }
                }
            }
            LazyFetchHint::ColumnsAndForeignKeys { database, table } => {
                let (cols_res, fks_res) = tokio::join!(
                    session.list_columns(database, table),
                    session.list_foreign_keys(database, table)
                );
                if let Ok(mut guard) = cache.write() {
                    let cat = guard.get_or_create(conn_id);
                    if let Ok(cols) = cols_res {
                        cat.set_columns(database, table, cols);
                    }
                    if let Ok(fks) = fks_res {
                        cat.set_foreign_keys(database, table, fks);
                    }
                }
            }
            LazyFetchHint::Routines { database } => {
                if let Ok(routines) = session.list_routines(database).await
                    && let Ok(mut guard) = cache.write()
                {
                    guard.get_or_create(conn_id).set_routines(database, routines);
                }
            }
        }
    }
}

fn candidates_to_lsp_items(rope: &Rope, result: &CompletionResult) -> Vec<CompletionItem> {
    let lsp_range = byte_range_to_lsp_range(rope, &result.replace_range);
    result
        .items
        .iter()
        .enumerate()
        .map(|(idx, cand)| candidate_to_lsp_item(idx, cand, lsp_range))
        .collect()
}

fn candidate_to_lsp_item(
    idx: usize,
    cand: &CompletionCandidate,
    replace_range: lsp_types::Range,
) -> CompletionItem {
    let kind = match cand.kind {
        CompletionKind::Keyword => CompletionItemKind::KEYWORD,
        CompletionKind::Database => CompletionItemKind::MODULE,
        CompletionKind::Table => CompletionItemKind::CLASS,
        CompletionKind::View => CompletionItemKind::INTERFACE,
        CompletionKind::Column => CompletionItemKind::FIELD,
        CompletionKind::Function => CompletionItemKind::FUNCTION,
        CompletionKind::Type => CompletionItemKind::TYPE_PARAMETER,
        CompletionKind::Snippet => CompletionItemKind::SNIPPET,
    };

    let detail = if cand.detail.is_empty() {
        format!("[{}]", cand.kind.badge())
    } else {
        format!("[{}] {}", cand.kind.badge(), cand.detail)
    };

    CompletionItem {
        label: cand.label.clone(),
        kind: Some(kind),
        detail: Some(detail),
        documentation: cand
            .documentation
            .as_ref()
            .map(|d| Documentation::String(d.clone())),
        sort_text: Some(format!("{idx:05}")),
        filter_text: Some(cand.label.clone()),
        insert_text: Some(cand.insert_text.clone()),
        text_edit: Some(CompletionTextEdit::Edit(TextEdit {
            range: replace_range,
            new_text: cand.insert_text.clone(),
        })),
        ..Default::default()
    }
}

fn byte_range_to_lsp_range(rope: &Rope, range: &Range<usize>) -> lsp_types::Range {
    let start: Position = rope.offset_to_position(range.start.min(rope.len()));
    let end: Position = rope.offset_to_position(range.end.min(rope.len()));
    lsp_types::Range { start, end }
}
