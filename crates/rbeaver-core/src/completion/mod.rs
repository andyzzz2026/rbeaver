//! Pure-Rust, context- and dialect-aware SQL Auto-Suggestion & IntelliSense engine
//! modeled after DBeaver and JetBrains DataGrip.

pub mod analyzer;
pub mod dialects;

use std::collections::HashSet;
use std::ops::Range;

use crate::catalog_cache::{ConnectionCatalog, normalize_catalog_key};
use crate::config::EngineKind;
use crate::metadata::{ColumnDefinition, ForeignKeyInfo};

pub use analyzer::{AnalyzedQuery, QueryScope, SqlContext, TableBinding, analyze_sql_at_cursor};
pub use dialects::{
    DialectCastType, DialectDictionary, DialectFunction, DialectKeyword, KeywordRole,
    dictionary_for_engine, quote_identifier_if_needed,
};

/// Semantic category of a SQL completion candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CompletionKind {
    Keyword,
    Database,
    Table,
    View,
    Column,
    Function,
    Type,
    Snippet,
}

impl CompletionKind {
    /// Short icon/badge prefix for display or accessibility.
    pub const fn badge(self) -> &'static str {
        match self {
            Self::Keyword => "KW",
            Self::Database => "DB",
            Self::Table => "TBL",
            Self::View => "VIEW",
            Self::Column => "COL",
            Self::Function => "FN",
            Self::Type => "TYPE",
            Self::Snippet => "JOIN",
        }
    }
}

/// User preference for keyword casing when inserting SQL keywords.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KeywordCaseMode {
    /// Mirror the user's typed casing (`SELE` -> `SELECT`, `select * fr` -> `from`).
    #[default]
    MatchTyped,
    /// Always insert keywords in `UPPERCASE`.
    Uppercase,
    /// Always insert keywords in `lowercase`.
    Lowercase,
}

/// Lightweight column descriptor used by the Data Grid SQL Filter Bar when completing
/// against an already-fetched [`crate::ResultBatch`] without needing a catalog lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterColumnHint {
    pub name: String,
    pub raw_type: String,
    pub is_primary_key: bool,
    pub nullable: bool,
}

/// Input parameters for a SQL completion request.
#[derive(Debug, Clone)]
pub struct CompletionRequest<'a> {
    pub sql: &'a str,
    pub cursor_byte: usize,
    pub engine: EngineKind,
    pub active_database: Option<&'a str>,
    pub catalog: Option<&'a ConnectionCatalog>,
    pub case_mode: KeywordCaseMode,
    /// When `true`, treats `sql` as a standalone `WHERE` expression (Data Grid Filter Bar).
    pub filter_mode: bool,
    /// Optional known result-grid columns for `filter_mode` completion.
    pub filter_columns: &'a [FilterColumnHint],
    /// Maximum number of ranked candidates to return (default 80).
    pub max_results: usize,
}

impl<'a> CompletionRequest<'a> {
    pub fn new(sql: &'a str, cursor_byte: usize, engine: EngineKind) -> Self {
        Self {
            sql,
            cursor_byte,
            engine,
            active_database: None,
            catalog: None,
            case_mode: KeywordCaseMode::MatchTyped,
            filter_mode: false,
            filter_columns: &[],
            max_results: 80,
        }
    }
}

/// A single ranked SQL completion candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionCandidate {
    /// Display label shown in the popup menu (e.g. `resume_revision`, `from`, `COUNT()`).
    pub label: String,
    /// Exact text inserted into the buffer to replace `replace_range`.
    pub insert_text: String,
    /// Semantic kind (drives icon/category display).
    pub kind: CompletionKind,
    /// Right-aligned muted detail (e.g. `varchar(255) • PK`, `Table (seeker)`, `Builtin function`).
    pub detail: String,
    /// Optional longer documentation shown in hover/preview.
    pub documentation: Option<String>,
    /// True for primary key columns (rendered with PK indicator).
    pub is_primary_key: bool,
    /// Composite relevance score (higher is better).
    pub score: i32,
}

/// Hint telling the host UI which uncached metadata can be lazily fetched in the background
/// to enrich completions for this cursor position.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum LazyFetchHint {
    Databases,
    TablesAndViews { database: String },
    ColumnsAndForeignKeys { database: String, table: String },
    Routines { database: String },
}

/// Output of [`complete_sql`].
#[derive(Debug, Clone)]
pub struct CompletionResult {
    pub context: SqlContext,
    pub prefix: String,
    /// Byte range in the original SQL string to replace when accepting a candidate.
    pub replace_range: Range<usize>,
    /// Ranked completion candidates (best first).
    pub items: Vec<CompletionCandidate>,
    /// Missing metadata items that the caller may lazily fetch via `TokioBridge`.
    pub lazy_fetches: Vec<LazyFetchHint>,
}

/// Hover documentation resolved for an identifier under the cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoverInfo {
    pub title: String,
    pub markdown: String,
    pub range: Range<usize>,
}

/// Computes ranked SQL auto-suggestions for the given [`CompletionRequest`].
pub fn complete_sql(req: &CompletionRequest<'_>) -> CompletionResult {
    let analyzed = analyze_sql_at_cursor(req.sql, req.cursor_byte, req.engine, req.filter_mode);
    let prefix = analyzed.prefix.clone();
    let replace_range = analyzed.replace_range.clone();
    let context = analyzed.context.clone();

    if context == SqlContext::InsideStringOrComment {
        return CompletionResult {
            context,
            prefix,
            replace_range,
            items: Vec::new(),
            lazy_fetches: Vec::new(),
        };
    }

    let dict = dictionary_for_engine(req.engine);
    let mut candidates: Vec<CompletionCandidate> = Vec::new();
    let mut lazy_fetches: Vec<LazyFetchHint> = Vec::new();
    let mut seen_keys: HashSet<(CompletionKind, String)> = HashSet::new();

    match &context {
        SqlContext::InsideStringOrComment => {}
        SqlContext::TypeCast => {
            for cast in &dict.cast_types {
                push_scored(
                    &mut candidates,
                    &mut seen_keys,
                    &prefix,
                    CompletionKind::Type,
                    cast.name.to_string(),
                    cast.name.to_string(),
                    cast.detail.to_string(),
                    None,
                    false,
                    500,
                );
            }
        }

        SqlContext::QualifiedMember {
            chain,
            in_table_position,
        } => {
            collect_qualified_member_candidates(
                req,
                &analyzed,
                chain,
                *in_table_position,
                &mut candidates,
                &mut seen_keys,
                &mut lazy_fetches,
            );
        }

        SqlContext::StatementStart => {
            for kw in &dict.keywords {
                if kw.role == KeywordRole::StatementStart {
                    let formatted = format_keyword_case(
                        kw.text,
                        &prefix,
                        req.case_mode,
                        analyzed.statement_prefers_uppercase,
                    );
                    let insert = kw
                        .insert_text
                        .map(|t| {
                            format_keyword_case(
                                t,
                                &prefix,
                                req.case_mode,
                                analyzed.statement_prefers_uppercase,
                            )
                        })
                        .unwrap_or_else(|| formatted.clone());
                    push_scored(
                        &mut candidates,
                        &mut seen_keys,
                        &prefix,
                        CompletionKind::Keyword,
                        formatted,
                        insert,
                        kw.detail.to_string(),
                        None,
                        false,
                        500,
                    );
                }
            }
        }

        SqlContext::TableReference => {
            // 1. CTEs defined in this query
            for (cte_name, _) in &analyzed.scope.ctes {
                push_scored(
                    &mut candidates,
                    &mut seen_keys,
                    &prefix,
                    CompletionKind::View,
                    cte_name.clone(),
                    quote_identifier_if_needed(req.engine, cte_name),
                    "CTE".to_string(),
                    None,
                    false,
                    460,
                );
            }

            // 2. Tables & views in the active database/schema
            if let Some(active_db) = req.active_database {
                collect_tables_and_views_for_db(
                    req,
                    active_db,
                    &prefix,
                    420,
                    &mut candidates,
                    &mut seen_keys,
                    &mut lazy_fetches,
                );
            }

            // 3. Cached databases / schemas
            if let Some(catalog) = req.catalog {
                if let Some(dbs) = catalog.databases() {
                    for db in dbs {
                        let detail = match req.engine {
                            EngineKind::PostgreSql => "Schema".to_string(),
                            EngineKind::MySql | EngineKind::MariaDb => "Database".to_string(),
                        };
                        push_scored(
                            &mut candidates,
                            &mut seen_keys,
                            &prefix,
                            CompletionKind::Database,
                            db.name.clone(),
                            quote_identifier_if_needed(req.engine, &db.name),
                            detail,
                            None,
                            false,
                            310,
                        );
                    }
                } else {
                    push_lazy_unique(&mut lazy_fetches, LazyFetchHint::Databases);
                }
            }
        }

        SqlContext::AfterSelectExpr => {
            // Strongly rank `FROM` & `AS` above functions (e.g. `select * fr` -> `from` #1).
            for kw in &dict.keywords {
                let bonus = match kw.role {
                    KeywordRole::AfterSelectExpr => 560,
                    KeywordRole::Clause => 320,
                    KeywordRole::Operator => 220,
                    KeywordRole::Snippet => 180,
                    _ => continue,
                };
                let formatted = format_keyword_case(
                    kw.text,
                    &prefix,
                    req.case_mode,
                    analyzed.statement_prefers_uppercase,
                );
                let insert = kw
                    .insert_text
                    .map(|t| {
                        format_keyword_case(
                            t,
                            &prefix,
                            req.case_mode,
                            analyzed.statement_prefers_uppercase,
                        )
                    })
                    .unwrap_or_else(|| formatted.clone());
                let kind = if kw.role == KeywordRole::Snippet {
                    CompletionKind::Snippet
                } else {
                    CompletionKind::Keyword
                };
                push_scored(
                    &mut candidates,
                    &mut seen_keys,
                    &prefix,
                    kind,
                    formatted,
                    insert,
                    kw.detail.to_string(),
                    None,
                    false,
                    bonus,
                );
            }

            // Include functions at a lower priority so substring matches like `convert_from()`
            // still appear below `from`.
            collect_function_candidates(req, &dict, &prefix, 120, &mut candidates, &mut seen_keys);
            collect_in_scope_columns(
                req,
                &analyzed,
                &prefix,
                260,
                &mut candidates,
                &mut seen_keys,
                &mut lazy_fetches,
            );
        }

        SqlContext::SelectList => {
            collect_in_scope_columns(
                req,
                &analyzed,
                &prefix,
                460,
                &mut candidates,
                &mut seen_keys,
                &mut lazy_fetches,
            );
            collect_in_scope_aliases(req, &analyzed, &prefix, 410, &mut candidates, &mut seen_keys);
            collect_function_candidates(req, &dict, &prefix, 340, &mut candidates, &mut seen_keys);
            collect_keywords_by_roles(
                req,
                &dict,
                &analyzed,
                &prefix,
                &[
                    (KeywordRole::Modifier, 360),
                    (KeywordRole::Snippet, 320),
                    (KeywordRole::Operator, 240),
                    (KeywordRole::AfterSelectExpr, 200),
                ],
                &mut candidates,
                &mut seen_keys,
            );
        }

        SqlContext::JoinOn => {
            collect_smart_join_on_candidates(
                req,
                &analyzed,
                &prefix,
                &mut candidates,
                &mut seen_keys,
                &mut lazy_fetches,
            );
            collect_in_scope_aliases(req, &analyzed, &prefix, 420, &mut candidates, &mut seen_keys);
            collect_in_scope_columns(
                req,
                &analyzed,
                &prefix,
                380,
                &mut candidates,
                &mut seen_keys,
                &mut lazy_fetches,
            );
            collect_keywords_by_roles(
                req,
                &dict,
                &analyzed,
                &prefix,
                &[(KeywordRole::Operator, 260), (KeywordRole::Clause, 200)],
                &mut candidates,
                &mut seen_keys,
            );
        }

        SqlContext::WhereOrFilter => {
            collect_in_scope_columns(
                req,
                &analyzed,
                &prefix,
                470,
                &mut candidates,
                &mut seen_keys,
                &mut lazy_fetches,
            );
            collect_in_scope_aliases(req, &analyzed, &prefix, 420, &mut candidates, &mut seen_keys);
            collect_function_candidates(req, &dict, &prefix, 310, &mut candidates, &mut seen_keys);
            collect_keywords_by_roles(
                req,
                &dict,
                &analyzed,
                &prefix,
                &[
                    (KeywordRole::Operator, 350),
                    (KeywordRole::Clause, 340),
                    (KeywordRole::JoinClause, 330),
                    (KeywordRole::DmlDdl, 260),
                    (KeywordRole::Snippet, 280),
                ],
                &mut candidates,
                &mut seen_keys,
            );
        }

        SqlContext::GroupOrOrderBy => {
            collect_in_scope_columns(
                req,
                &analyzed,
                &prefix,
                480,
                &mut candidates,
                &mut seen_keys,
                &mut lazy_fetches,
            );
            collect_in_scope_aliases(req, &analyzed, &prefix, 410, &mut candidates, &mut seen_keys);
            collect_keywords_by_roles(
                req,
                &dict,
                &analyzed,
                &prefix,
                &[
                    (KeywordRole::Modifier, 400),
                    (KeywordRole::Clause, 320),
                ],
                &mut candidates,
                &mut seen_keys,
            );
        }

        SqlContext::InsertColumns { schema, table } => {
            collect_columns_for_table(
                req,
                schema.as_deref().or(req.active_database),
                table,
                &prefix,
                500,
                &mut candidates,
                &mut seen_keys,
                &mut lazy_fetches,
            );
        }

        SqlContext::UpdateSet { schema, table } => {
            collect_columns_for_table(
                req,
                schema.as_deref().or(req.active_database),
                table,
                &prefix,
                500,
                &mut candidates,
                &mut seen_keys,
                &mut lazy_fetches,
            );
            collect_keywords_by_roles(
                req,
                &dict,
                &analyzed,
                &prefix,
                &[(KeywordRole::Clause, 300), (KeywordRole::Operator, 240)],
                &mut candidates,
                &mut seen_keys,
            );
        }
    }

    // Sort by descending score, then primary key, then shorter label, then alphabetical.
    candidates.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| b.is_primary_key.cmp(&a.is_primary_key))
            .then_with(|| a.label.len().cmp(&b.label.len()))
            .then_with(|| {
                a.label
                    .to_ascii_lowercase()
                    .cmp(&b.label.to_ascii_lowercase())
            })
    });

    if candidates.len() > req.max_results {
        candidates.truncate(req.max_results);
    }

    CompletionResult {
        context,
        prefix,
        replace_range,
        items: candidates,
        lazy_fetches,
    }
}

/// Resolves lightweight hover information for the identifier at `cursor_byte`.
pub fn hover_sql(
    sql: &str,
    cursor_byte: usize,
    engine: EngineKind,
    active_database: Option<&str>,
    catalog: Option<&ConnectionCatalog>,
) -> Option<HoverInfo> {
    if cursor_byte > sql.len() || sql.is_empty() {
        return None;
    }
    // Find identifier span around cursor_byte.
    let bytes = sql.as_bytes();
    let mut start = cursor_byte.min(sql.len());
    while start > 0 && is_ident_byte(bytes[start - 1]) {
        start -= 1;
    }
    let mut end = cursor_byte.min(sql.len());
    while end < bytes.len() && is_ident_byte(bytes[end]) {
        end += 1;
    }
    if start >= end {
        return None;
    }
    let ident = &sql[start..end];
    let analyzed = analyze_sql_at_cursor(sql, end, engine, false);

    // Check if preceded by `qualifier.`
    let qualifier = if start >= 2 && bytes[start - 1] == b'.' {
        let mut q_start = start - 1;
        while q_start > 0 && is_ident_byte(bytes[q_start - 1]) {
            q_start -= 1;
        }
        if q_start < start - 1 {
            Some(&sql[q_start..start - 1])
        } else {
            None
        }
    } else {
        None
    };

    if let Some(cat) = catalog {
        if let Some(q) = qualifier {
            // Could be `alias.column`, `table.column`, or `schema.table`
            if let Some(binding) = analyzed.scope.resolve_qualifier(q) {
                if let Some(db) = binding.schema.as_deref().or(active_database)
                    && let Some(cols) = cat.columns(db, &binding.table)
                    && let Some(col) = cols.iter().find(|c| c.name.eq_ignore_ascii_case(ident))
                {
                    return Some(HoverInfo {
                        title: format!("{}.{}", binding.table, col.name),
                        markdown: format_column_hover(db, &binding.table, col),
                        range: start..end,
                    });
                }
            }
            if let Some(tables) = cat.tables(q)
                && let Some(tbl) = tables.iter().find(|t| t.name.eq_ignore_ascii_case(ident))
            {
                let mut md = format!("**Table** `{}.{}`", q, tbl.name);
                if let Some(engine_name) = &tbl.engine {
                    md.push_str(&format!(" ({engine_name})"));
                }
                if let Some(rows) = tbl.row_estimate {
                    md.push_str(&format!("\n\nEstimated rows: ~{rows}"));
                }
                if let Some(comment) = &tbl.comment
                    && !comment.is_empty()
                {
                    md.push_str(&format!("\n\n{comment}"));
                }
                return Some(HoverInfo {
                    title: tbl.name.clone(),
                    markdown: md,
                    range: start..end,
                });
            }
        } else {
            // Unqualified: check alias -> table, then table in active_db, then column in scope.
            if let Some(binding) = analyzed.scope.resolve_qualifier(ident) {
                let db_label = binding
                    .schema
                    .as_deref()
                    .or(active_database)
                    .unwrap_or("default");
                let mut md = format!("**Table** `{}.{}`", db_label, binding.table);
                if let Some(alias) = &binding.alias {
                    md.push_str(&format!(" (alias `{alias}`)"));
                }
                if let Some(cols) = cat.columns(db_label, &binding.table) {
                    md.push_str(&format!("\n\n{} columns", cols.len()));
                }
                return Some(HoverInfo {
                    title: binding.table.clone(),
                    markdown: md,
                    range: start..end,
                });
            }
            for binding in &analyzed.scope.tables {
                if let Some(db) = binding.schema.as_deref().or(active_database)
                    && let Some(cols) = cat.columns(db, &binding.table)
                    && let Some(col) = cols.iter().find(|c| c.name.eq_ignore_ascii_case(ident))
                {
                    return Some(HoverInfo {
                        title: format!("{}.{}", binding.table, col.name),
                        markdown: format_column_hover(db, &binding.table, col),
                        range: start..end,
                    });
                }
            }
        }
    }

    // Built-in dialect function hover fallback
    let dict = dictionary_for_engine(engine);
    if let Some(f) = dict
        .functions
        .iter()
        .find(|f| f.name.eq_ignore_ascii_case(ident))
    {
        return Some(HoverInfo {
            title: f.name.to_string(),
            markdown: format!("```sql\n{}\n```\n\n{}", f.signature, f.detail),
            range: start..end,
        });
    }

    None
}

fn format_column_hover(db: &str, table: &str, col: &ColumnDefinition) -> String {
    let mut parts = vec![format!("`{}`", col.data_type)];
    if col.is_primary_key {
        parts.push("**PRIMARY KEY**".to_string());
    }
    if col.nullable {
        parts.push("NULL".to_string());
    } else {
        parts.push("NOT NULL".to_string());
    }
    let mut md = format!(
        "**Column** `{}.{}.{}`\n\n{}",
        db,
        table,
        col.name,
        parts.join(" • ")
    );
    if let Some(def) = &col.default_value {
        md.push_str(&format!("\n\nDefault: `{def}`"));
    }
    if let Some(comment) = &col.comment
        && !comment.is_empty()
    {
        md.push_str(&format!("\n\n{comment}"));
    }
    md
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

fn collect_qualified_member_candidates(
    req: &CompletionRequest<'_>,
    analyzed: &AnalyzedQuery,
    chain: &[String],
    in_table_position: bool,
    candidates: &mut Vec<CompletionCandidate>,
    seen_keys: &mut HashSet<(CompletionKind, String)>,
    lazy_fetches: &mut Vec<LazyFetchHint>,
) {
    let prefix = &analyzed.prefix;

    // 2-segment chain: `schema.table.<cursor>` -> columns of `schema.table`
    if chain.len() >= 2 {
        let db = &chain[chain.len() - 2];
        let table = &chain[chain.len() - 1];
        collect_columns_for_table(
            req,
            Some(db.as_str()),
            table,
            prefix,
            520,
            candidates,
            seen_keys,
            lazy_fetches,
        );
        return;
    }

    let qualifier = &chain[0];

    // Table reference position (`SELECT * FROM seeker.<cursor>`):
    // Strictly list tables & views inside `seeker`.
    if in_table_position {
        collect_tables_and_views_for_db(
            req,
            qualifier,
            prefix,
            500,
            candidates,
            seen_keys,
            lazy_fetches,
        );
        return;
    }

    // Expression / column position (`SELECT rr.<cursor> FROM ... rr`, `WHERE users.<cursor>`):
    // 1. Resolve via QueryScope (alias, table name, CTE, or aliased subquery)
    if let Some(binding) = analyzed.scope.resolve_qualifier(qualifier) {
        if let Some(projected) = &binding.projected_columns {
            for col in projected {
                push_scored(
                    candidates,
                    seen_keys,
                    prefix,
                    CompletionKind::Column,
                    col.clone(),
                    quote_identifier_if_needed(req.engine, col),
                    format!("Column ({})", binding.table),
                    None,
                    false,
                    520,
                );
            }
            if !projected.is_empty() {
                return;
            }
        }
        let target_db = binding.schema.as_deref().or(req.active_database);
        collect_columns_for_table(
            req,
            target_db,
            &binding.table,
            prefix,
            520,
            candidates,
            seen_keys,
            lazy_fetches,
        );
        return;
    }

    // 2. If `filter_mode` has grid columns, offer them for `table.<cursor>`
    if req.filter_mode && !req.filter_columns.is_empty() {
        for col in req.filter_columns {
            let detail = format_filter_col_detail(col);
            push_scored(
                candidates,
                seen_keys,
                prefix,
                CompletionKind::Column,
                col.name.clone(),
                quote_identifier_if_needed(req.engine, &col.name),
                detail,
                None,
                col.is_primary_key,
                500,
            );
        }
        return;
    }

    // 3. Check if `qualifier` is a known database/schema -> list its tables & views
    if let Some(catalog) = req.catalog
        && (catalog.resolve_database_name(qualifier).is_some()
            || catalog.has_tables(qualifier)
            || catalog.has_views(qualifier))
    {
        collect_tables_and_views_for_db(
            req,
            qualifier,
            prefix,
            480,
            candidates,
            seen_keys,
            lazy_fetches,
        );
        return;
    }

    // 4. Fallback: treat `qualifier` as a table in `active_database`
    if let Some(active_db) = req.active_database {
        collect_columns_for_table(
            req,
            Some(active_db),
            qualifier,
            prefix,
            480,
            candidates,
            seen_keys,
            lazy_fetches,
        );
    }
}

fn collect_tables_and_views_for_db(
    req: &CompletionRequest<'_>,
    database: &str,
    prefix: &str,
    base_bonus: i32,
    candidates: &mut Vec<CompletionCandidate>,
    seen_keys: &mut HashSet<(CompletionKind, String)>,
    lazy_fetches: &mut Vec<LazyFetchHint>,
) {
    let Some(catalog) = req.catalog else {
        push_lazy_unique(
            lazy_fetches,
            LazyFetchHint::TablesAndViews {
                database: database.to_string(),
            },
        );
        return;
    };

    let has_tables = catalog.has_tables(database);
    let has_views = catalog.has_views(database);
    if !has_tables && !has_views {
        push_lazy_unique(
            lazy_fetches,
            LazyFetchHint::TablesAndViews {
                database: database.to_string(),
            },
        );
        return;
    }

    if let Some(tables) = catalog.tables(database) {
        for tbl in tables {
            let detail = match &tbl.engine {
                Some(eng) if !eng.is_empty() => format!("Table ({database}, {eng})"),
                _ => format!("Table ({database})"),
            };
            push_scored(
                candidates,
                seen_keys,
                prefix,
                CompletionKind::Table,
                tbl.name.clone(),
                quote_identifier_if_needed(req.engine, &tbl.name),
                detail,
                tbl.comment.clone(),
                false,
                base_bonus,
            );
        }
    }

    if let Some(views) = catalog.views(database) {
        for view in views {
            let kind_label = if view.is_materialized {
                "Mat. View"
            } else {
                "View"
            };
            push_scored(
                candidates,
                seen_keys,
                prefix,
                CompletionKind::View,
                view.name.clone(),
                quote_identifier_if_needed(req.engine, &view.name),
                format!("{kind_label} ({database})"),
                None,
                false,
                base_bonus - 15,
            );
        }
    }
}

fn collect_columns_for_table(
    req: &CompletionRequest<'_>,
    database: Option<&str>,
    table: &str,
    prefix: &str,
    base_bonus: i32,
    candidates: &mut Vec<CompletionCandidate>,
    seen_keys: &mut HashSet<(CompletionKind, String)>,
    lazy_fetches: &mut Vec<LazyFetchHint>,
) {
    let Some(db) = database else {
        return;
    };
    let Some(catalog) = req.catalog else {
        push_lazy_unique(
            lazy_fetches,
            LazyFetchHint::ColumnsAndForeignKeys {
                database: db.to_string(),
                table: table.to_string(),
            },
        );
        return;
    };

    if let Some(columns) = catalog.columns(db, table) {
        for col in columns {
            let detail = format_column_detail(col);
            let pk_bonus = if col.is_primary_key { 25 } else { 0 };
            push_scored(
                candidates,
                seen_keys,
                prefix,
                CompletionKind::Column,
                col.name.clone(),
                quote_identifier_if_needed(req.engine, &col.name),
                detail,
                col.comment.clone(),
                col.is_primary_key,
                base_bonus + pk_bonus,
            );
        }
    } else {
        push_lazy_unique(
            lazy_fetches,
            LazyFetchHint::ColumnsAndForeignKeys {
                database: db.to_string(),
                table: table.to_string(),
            },
        );
    }
}

fn collect_in_scope_columns(
    req: &CompletionRequest<'_>,
    analyzed: &AnalyzedQuery,
    prefix: &str,
    base_bonus: i32,
    candidates: &mut Vec<CompletionCandidate>,
    seen_keys: &mut HashSet<(CompletionKind, String)>,
    lazy_fetches: &mut Vec<LazyFetchHint>,
) {
    if req.filter_mode && !req.filter_columns.is_empty() {
        for col in req.filter_columns {
            let pk_bonus = if col.is_primary_key { 25 } else { 0 };
            push_scored(
                candidates,
                seen_keys,
                prefix,
                CompletionKind::Column,
                col.name.clone(),
                quote_identifier_if_needed(req.engine, &col.name),
                format_filter_col_detail(col),
                None,
                col.is_primary_key,
                base_bonus + pk_bonus,
            );
        }
    }

    for binding in &analyzed.scope.tables {
        if let Some(projected) = &binding.projected_columns {
            for col in projected {
                push_scored(
                    candidates,
                    seen_keys,
                    prefix,
                    CompletionKind::Column,
                    col.clone(),
                    quote_identifier_if_needed(req.engine, col),
                    format!("Column ({})", binding.effective_name()),
                    None,
                    false,
                    base_bonus,
                );
            }
            continue;
        }
        let target_db = binding.schema.as_deref().or(req.active_database);
        collect_columns_for_table(
            req,
            target_db,
            &binding.table,
            prefix,
            base_bonus,
            candidates,
            seen_keys,
            lazy_fetches,
        );
    }
}

fn collect_in_scope_aliases(
    req: &CompletionRequest<'_>,
    analyzed: &AnalyzedQuery,
    prefix: &str,
    base_bonus: i32,
    candidates: &mut Vec<CompletionCandidate>,
    seen_keys: &mut HashSet<(CompletionKind, String)>,
) {
    for binding in &analyzed.scope.tables {
        let name = binding.effective_name();
        let detail = if let Some(alias) = &binding.alias {
            format!("Alias for {} ({alias})", binding.table)
        } else {
            format!("Table in scope")
        };
        push_scored(
            candidates,
            seen_keys,
            prefix,
            CompletionKind::Table,
            name.to_string(),
            quote_identifier_if_needed(req.engine, name),
            detail,
            None,
            false,
            base_bonus,
        );
    }
}

fn collect_smart_join_on_candidates(
    req: &CompletionRequest<'_>,
    analyzed: &AnalyzedQuery,
    prefix: &str,
    candidates: &mut Vec<CompletionCandidate>,
    seen_keys: &mut HashSet<(CompletionKind, String)>,
    lazy_fetches: &mut Vec<LazyFetchHint>,
) {
    if analyzed.scope.tables.len() < 2 {
        return;
    }
    let right = analyzed.scope.tables.last().unwrap();
    let left_tables = &analyzed.scope.tables[..analyzed.scope.tables.len() - 1];
    let right_db = right.schema.as_deref().or(req.active_database);
    let right_ref = right.effective_name();

    let Some(catalog) = req.catalog else {
        return;
    };

    if let Some(rdb) = right_db
        && !catalog.has_foreign_keys(rdb, &right.table)
    {
        push_lazy_unique(
            lazy_fetches,
            LazyFetchHint::ColumnsAndForeignKeys {
                database: rdb.to_string(),
                table: right.table.clone(),
            },
        );
    }

    let mut found_fk_predicate = false;

    for left in left_tables {
        let left_db = left.schema.as_deref().or(req.active_database);
        let left_ref = left.effective_name();

        // 1. Foreign keys defined on `right` pointing to `left`
        if let Some(rdb) = right_db
            && let Some(fks) = catalog.foreign_keys(rdb, &right.table)
        {
            for fk in fks {
                if fk_matches_table(fk, left_db, &left.table) {
                    if let Some(expr) = build_fk_join_expr(right_ref, left_ref, fk, false) {
                        found_fk_predicate = true;
                        push_scored(
                            candidates,
                            seen_keys,
                            prefix,
                            CompletionKind::Snippet,
                            expr.clone(),
                            expr,
                            format!("FK: {}", fk.name),
                            None,
                            false,
                            720,
                        );
                    }
                }
            }
        }

        // 2. Foreign keys defined on `left` pointing to `right`
        if let Some(ldb) = left_db
            && let Some(fks) = catalog.foreign_keys(ldb, &left.table)
        {
            for fk in fks {
                if fk_matches_table(fk, right_db, &right.table) {
                    if let Some(expr) = build_fk_join_expr(left_ref, right_ref, fk, true) {
                        found_fk_predicate = true;
                        push_scored(
                            candidates,
                            seen_keys,
                            prefix,
                            CompletionKind::Snippet,
                            expr.clone(),
                            expr,
                            format!("FK: {}", fk.name),
                            None,
                            false,
                            720,
                        );
                    }
                }
            }
        }

        // 3. Naming-convention fallback (`o.user_id = u.id` or `u.id = o.user_id`)
        if !found_fk_predicate
            && let (Some(rdb), Some(ldb)) = (right_db, left_db)
            && let (Some(rcols), Some(lcols)) = (
                catalog.columns(rdb, &right.table),
                catalog.columns(ldb, &left.table),
            )
        {
            let left_singular = singularize(&left.table);
            let right_singular = singularize(&right.table);
            let left_fk_guess = format!("{left_singular}_id");
            let right_fk_guess = format!("{right_singular}_id");

            if rcols.iter().any(|c| c.name.eq_ignore_ascii_case(&left_fk_guess))
                && lcols.iter().any(|c| c.name.eq_ignore_ascii_case("id"))
            {
                let expr = format!("{right_ref}.{left_fk_guess} = {left_ref}.id");
                push_scored(
                    candidates,
                    seen_keys,
                    prefix,
                    CompletionKind::Snippet,
                    expr.clone(),
                    expr,
                    "Suggested join condition".to_string(),
                    None,
                    false,
                    580,
                );
            } else if lcols
                .iter()
                .any(|c| c.name.eq_ignore_ascii_case(&right_fk_guess))
                && rcols.iter().any(|c| c.name.eq_ignore_ascii_case("id"))
            {
                let expr = format!("{right_ref}.id = {left_ref}.{right_fk_guess}");
                push_scored(
                    candidates,
                    seen_keys,
                    prefix,
                    CompletionKind::Snippet,
                    expr.clone(),
                    expr,
                    "Suggested join condition".to_string(),
                    None,
                    false,
                    580,
                );
            }
        }
    }
}

fn fk_matches_table(fk: &ForeignKeyInfo, target_db: Option<&str>, target_table: &str) -> bool {
    if normalize_catalog_key(&fk.referenced_table) != normalize_catalog_key(target_table) {
        return false;
    }
    if let (Some(ref_schema), Some(tdb)) = (&fk.referenced_schema, target_db) {
        return normalize_catalog_key(ref_schema) == normalize_catalog_key(tdb);
    }
    true
}

fn build_fk_join_expr(
    source_ref: &str,
    target_ref: &str,
    fk: &ForeignKeyInfo,
    reverse: bool,
) -> Option<String> {
    if fk.columns.is_empty() || fk.columns.len() != fk.referenced_columns.len() {
        return None;
    }
    let parts: Vec<String> = fk
        .columns
        .iter()
        .zip(fk.referenced_columns.iter())
        .map(|(src_col, tgt_col)| {
            if reverse {
                format!("{target_ref}.{tgt_col} = {source_ref}.{src_col}")
            } else {
                format!("{source_ref}.{src_col} = {target_ref}.{tgt_col}")
            }
        })
        .collect();
    Some(parts.join(" AND "))
}

fn singularize(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    if let Some(stem) = lower.strip_suffix("ies")
        && stem.len() >= 2
    {
        return format!("{stem}y");
    }
    if let Some(stem) = lower.strip_suffix('s')
        && !lower.ends_with("ss")
        && stem.len() >= 2
    {
        return stem.to_string();
    }
    lower
}

fn collect_keywords_by_roles(
    req: &CompletionRequest<'_>,
    dict: &DialectDictionary,
    analyzed: &AnalyzedQuery,
    prefix: &str,
    roles: &[(KeywordRole, i32)],
    candidates: &mut Vec<CompletionCandidate>,
    seen_keys: &mut HashSet<(CompletionKind, String)>,
) {
    for kw in &dict.keywords {
        let Some(&(_, bonus)) = roles.iter().find(|(r, _)| *r == kw.role) else {
            continue;
        };
        let formatted = format_keyword_case(
            kw.text,
            prefix,
            req.case_mode,
            analyzed.statement_prefers_uppercase,
        );
        let insert = kw
            .insert_text
            .map(|t| {
                format_keyword_case(
                    t,
                    prefix,
                    req.case_mode,
                    analyzed.statement_prefers_uppercase,
                )
            })
            .unwrap_or_else(|| formatted.clone());
        let kind = if kw.role == KeywordRole::Snippet {
            CompletionKind::Snippet
        } else {
            CompletionKind::Keyword
        };
        push_scored(
            candidates,
            seen_keys,
            prefix,
            kind,
            formatted,
            insert,
            kw.detail.to_string(),
            None,
            false,
            bonus,
        );
    }
}

fn collect_function_candidates(
    req: &CompletionRequest<'_>,
    dict: &DialectDictionary,
    prefix: &str,
    base_bonus: i32,
    candidates: &mut Vec<CompletionCandidate>,
    seen_keys: &mut HashSet<(CompletionKind, String)>,
) {
    let prefer_lower = match req.case_mode {
        KeywordCaseMode::Lowercase => true,
        KeywordCaseMode::Uppercase => false,
        KeywordCaseMode::MatchTyped => {
            let alpha: Vec<char> = prefix.chars().filter(|c| c.is_alphabetic()).collect();
            !alpha.is_empty() && alpha.iter().all(|c| c.is_lowercase())
        }
    };

    for f in &dict.functions {
        let fn_name = if prefer_lower {
            f.name.to_ascii_lowercase()
        } else {
            f.name.to_string()
        };
        let label = format!("{fn_name}()");
        let insert = if f.signature.contains('(') {
            format!("{fn_name}()")
        } else {
            fn_name
        };
        push_scored(
            candidates,
            seen_keys,
            prefix,
            CompletionKind::Function,
            label,
            insert,
            format!("{} — {}", f.signature, f.detail),
            None,
            false,
            base_bonus,
        );
    }

    // Include cached stored routines / extension functions (e.g. pg_proc) if present
    if let (Some(catalog), Some(db)) = (req.catalog, req.active_database)
        && let Some(routines) = catalog.routines(db)
    {
        for r in routines {
            let label = format!("{}()", r.name);
            let detail = match &r.return_type {
                Some(rt) => format!("Routine ({db}) -> {rt}"),
                None => format!("Routine ({db})"),
            };
            push_scored(
                candidates,
                seen_keys,
                prefix,
                CompletionKind::Function,
                label.clone(),
                label,
                detail,
                None,
                false,
                base_bonus - 20,
            );
        }
    }
}

fn format_column_detail(col: &ColumnDefinition) -> String {
    let mut parts = vec![col.data_type.clone()];
    if col.is_primary_key {
        parts.push("PK".to_string());
    } else if !col.nullable {
        parts.push("NOT NULL".to_string());
    }
    parts.join(" • ")
}

fn format_filter_col_detail(col: &FilterColumnHint) -> String {
    let mut parts = vec![col.raw_type.clone()];
    if col.is_primary_key {
        parts.push("PK".to_string());
    } else if !col.nullable {
        parts.push("NOT NULL".to_string());
    }
    parts.join(" • ")
}

#[allow(clippy::too_many_arguments)]
fn push_scored(
    candidates: &mut Vec<CompletionCandidate>,
    seen_keys: &mut HashSet<(CompletionKind, String)>,
    prefix: &str,
    kind: CompletionKind,
    label: String,
    insert_text: String,
    detail: String,
    documentation: Option<String>,
    is_primary_key: bool,
    context_bonus: i32,
) {
    let Some(match_score) = fuzzy_match_score(prefix, &label) else {
        return;
    };
    let dedup_key = (kind, label.to_ascii_lowercase());
    if !seen_keys.insert(dedup_key) {
        return;
    }
    candidates.push(CompletionCandidate {
        label,
        insert_text,
        kind,
        detail,
        documentation,
        is_primary_key,
        score: context_bonus + match_score,
    });
}

fn push_lazy_unique(list: &mut Vec<LazyFetchHint>, hint: LazyFetchHint) {
    if !list.contains(&hint) {
        list.push(hint);
    }
}

/// Applies smart case preservation to a canonical uppercase SQL keyword.
///
/// - `KeywordCaseMode::Uppercase` -> `SELECT`
/// - `KeywordCaseMode::Lowercase` -> `select`
/// - `KeywordCaseMode::MatchTyped`:
///   - `SELE` (all uppercase) -> `SELECT`
///   - `fr` (all lowercase) -> `from`
///   - Empty or mixed prefix -> follows `statement_prefers_uppercase` (defaulting to uppercase).
pub fn format_keyword_case(
    canonical_upper: &str,
    typed_prefix: &str,
    mode: KeywordCaseMode,
    statement_prefers_uppercase: Option<bool>,
) -> String {
    match mode {
        KeywordCaseMode::Uppercase => canonical_upper.to_string(),
        KeywordCaseMode::Lowercase => canonical_upper.to_ascii_lowercase(),
        KeywordCaseMode::MatchTyped => {
            let alphas: Vec<char> = typed_prefix.chars().filter(|c| c.is_alphabetic()).collect();
            if !alphas.is_empty() {
                if alphas.iter().all(|c| c.is_uppercase()) {
                    return canonical_upper.to_string();
                }
                if alphas.iter().all(|c| c.is_lowercase()) {
                    return canonical_upper.to_ascii_lowercase();
                }
            }
            if statement_prefers_uppercase == Some(false) {
                canonical_upper.to_ascii_lowercase()
            } else {
                canonical_upper.to_string()
            }
        }
    }
}

/// Multi-factor fuzzy matcher returning `Some(score)` when `query` matches `candidate`.
///
/// Ranking tiers:
/// 1. Empty query -> `Some(100)`
/// 2. Exact case-insensitive match -> `Some(420)`
/// 3. Prefix match -> `Some(340)` (minus slight length penalty)
/// 4. Snake_case / camelCase / space-separated initials match (e.g. `rr` -> `resume_revision`, `ca` -> `created_at`) -> `Some(260)`
/// 5. Contiguous substring match -> `Some(180)` (word-boundary substring gets +30)
/// 6. Ordered subsequence match -> `Some(90)` (only for queries >= 2 chars when no tighter match)
pub fn fuzzy_match_score(query: &str, candidate: &str) -> Option<i32> {
    if query.is_empty() {
        return Some(100);
    }

    let q = query.to_ascii_lowercase();
    let c = candidate.to_ascii_lowercase();
    // Strip trailing `()` for function matching so `count` matches `COUNT()` cleanly.
    let c_stem = c.strip_suffix("()").unwrap_or(&c);

    if c_stem == q || c == q {
        return Some(420);
    }
    if c_stem.starts_with(&q) {
        let len_penalty = (c_stem.len().saturating_sub(q.len())).min(40) as i32;
        return Some(340 - len_penalty);
    }

    // Snake_case / camelCase / word initials match (e.g. `rr` -> `resume_revision`, `lj` -> `LEFT JOIN`)
    let initials = extract_initials(candidate);
    if initials.starts_with(&q) && q.len() >= 2 {
        let len_penalty = (initials.len().saturating_sub(q.len())).min(20) as i32;
        return Some(260 - len_penalty);
    }

    // Contiguous substring match
    if let Some(pos) = c_stem.find(&q) {
        let boundary_bonus = if pos > 0
            && matches!(
                c_stem.as_bytes()[pos - 1],
                b'_' | b' ' | b'.' | b'-'
            ) {
            35
        } else {
            0
        };
        let pos_penalty = pos.min(30) as i32;
        return Some(180 + boundary_bonus - pos_penalty);
    }

    // Ordered character subsequence match (only for short queries >= 2 chars where chars match)
    if q.len() >= 2 {
        let mut c_chars = c_stem.chars();
        let mut matched_all = true;
        for qch in q.chars() {
            if !c_chars.any(|ch| ch == qch) {
                matched_all = false;
                break;
            }
        }
        if matched_all {
            let len_penalty = (c_stem.len().saturating_sub(q.len())).min(50) as i32;
            return Some(90 - len_penalty);
        }
    }

    None
}

fn extract_initials(text: &str) -> String {
    let mut out = String::new();
    let mut prev_sep = true;
    let mut prev_lower = false;
    for ch in text.chars() {
        if ch == '_' || ch == ' ' || ch == '-' || ch == '.' {
            prev_sep = true;
            prev_lower = false;
            continue;
        }
        if prev_sep || (prev_lower && ch.is_uppercase()) {
            out.push(ch.to_ascii_lowercase());
        }
        prev_sep = false;
        prev_lower = ch.is_lowercase();
    }
    out
}
