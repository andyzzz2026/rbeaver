use serde::{Deserialize, Serialize};

use crate::config::EngineKind;
use crate::error::{CoreError, CoreResult};
use crate::result::ColumnMeta;

/// A single SQL statement with its byte span in the original editor buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqlStatementSpan {
    /// Trimmed SQL text (without the trailing semicolon).
    pub sql: String,
    /// Byte offset where the trimmed statement begins in the source buffer.
    pub start_byte: usize,
    /// Byte offset (exclusive) where the trimmed statement ends in the source buffer.
    pub end_byte: usize,
}

/// Splits a SQL script into individual statements, respecting single/double/backtick/dollar-quoted
/// strings as well as `--`, `#`, and `/* ... */` (including nested) comments.
pub fn split_statements(input: &str) -> Vec<SqlStatementSpan> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut results = Vec::new();
    let mut stmt_start = 0usize;
    let mut i = 0usize;

    while i < len {
        match bytes[i] {
            b'\'' => {
                i = skip_quoted(bytes, i, b'\'');
            }
            b'"' => {
                i = skip_quoted(bytes, i, b'"');
            }
            b'`' => {
                i = skip_backtick(bytes, i);
            }
            b'$' => {
                if let Some(end) = try_skip_dollar_quoted(bytes, i) {
                    i = end;
                } else {
                    i += 1;
                }
            }
            b'-' if i + 1 < len && bytes[i + 1] == b'-' => {
                i = skip_line_comment(bytes, i + 2);
            }
            b'#' => {
                i = skip_line_comment(bytes, i + 1);
            }
            b'/' if i + 1 < len && bytes[i + 1] == b'*' => {
                i = skip_block_comment(bytes, i + 2);
            }
            b';' => {
                if let Some(span) = build_span(input, stmt_start, i) {
                    results.push(span);
                }
                i += 1;
                stmt_start = i;
            }
            _ => {
                i += 1;
            }
        }
    }

    if stmt_start < len
        && let Some(span) = build_span(input, stmt_start, len)
    {
        results.push(span);
    }

    results
}

/// Returns the SQL statement at `cursor_byte` (for `Ctrl+Enter` execute-at-cursor).
///
/// If the cursor lies inside a statement (inclusive of its boundaries), returns that statement.
/// If the cursor sits on a semicolon or trailing whitespace right after a statement, returns
/// the immediately preceding statement; otherwise falls back to the next statement if any.
pub fn statement_at_cursor(input: &str, cursor_byte: usize) -> Option<SqlStatementSpan> {
    let stmts = split_statements(input);
    if stmts.is_empty() {
        return None;
    }

    let clamped = cursor_byte.min(input.len());

    // Exact hit inside a statement span (inclusive of start and end).
    if let Some(stmt) = stmts
        .iter()
        .find(|s| clamped >= s.start_byte && clamped <= s.end_byte)
    {
        return Some(stmt.clone());
    }

    // Cursor is between statements or in trailing whitespace: prefer the nearest preceding statement
    // if the cursor is on the same line or after a semicolon before the next statement.
    let preceding = stmts.iter().rev().find(|s| s.end_byte < clamped);
    let following = stmts.iter().find(|s| s.start_byte > clamped);

    match (preceding, following) {
        (Some(prev), Some(next)) => {
            // If there is a newline between `prev` and `clamped` AND `clamped` is on the same
            // line as `next` (e.g., leading indentation before `next`), pick `next`.
            let between_prev = &input[prev.end_byte..clamped];
            let between_next = &input[clamped..next.start_byte];
            if between_prev.contains('\n') && !between_next.contains('\n') {
                Some(next.clone())
            } else {
                Some(prev.clone())
            }
        }
        (Some(prev), None) => Some(prev.clone()),
        (None, Some(next)) => Some(next.clone()),
        (None, None) => None,
    }
}

/// Returns `true` if the SQL statement is a mutating DML/DDL/DCL statement.
///
/// Handles leading comments, whitespace, and CTEs (`WITH ... INSERT/UPDATE/DELETE`).
pub fn is_mutating_statement(sql: &str) -> bool {
    let Some((first_kw, rest)) = next_sql_keyword(sql) else {
        return false;
    };

    if is_mutating_keyword(&first_kw) {
        return true;
    }

    // Handle CTEs: `WITH cte AS (...) INSERT/UPDATE/DELETE/MERGE ...`
    if first_kw == "WITH" {
        return cte_contains_mutating_main_statement(rest);
    }

    // Handle `EXPLAIN ANALYZE <mutating>` / `EXPLAIN (ANALYZE true, ...) <mutating>`
    // while keeping non-executing `EXPLAIN SELECT ...` / `EXPLAIN (ANALYZE false, ...) ...` read-only.
    if first_kw == "EXPLAIN" {
        return explain_executes_mutating_statement(rest);
    }

    false
}

fn explain_executes_mutating_statement(rest: &str) -> bool {
    let mut s = rest.trim_start();
    let mut analyze = false;

    if let Some(after_paren) = s.strip_prefix('(') {
        if let Some(close) = after_paren.find(')') {
            let opts = &after_paren[..close];
            for opt in opts.split(',') {
                let parts: Vec<&str> = opt.split_whitespace().collect();
                if parts
                    .first()
                    .is_some_and(|k| k.eq_ignore_ascii_case("ANALYZE"))
                {
                    let flag = parts.get(1).copied().unwrap_or("true");
                    analyze = !flag.eq_ignore_ascii_case("false")
                        && !flag.eq_ignore_ascii_case("off")
                        && flag != "0";
                }
            }
            s = after_paren[close + 1..].trim_start();
        }
    } else if let Some((kw, tail)) = next_sql_keyword(s)
        && kw == "ANALYZE"
    {
        analyze = true;
        s = tail;
    }

    analyze && is_mutating_statement(s)
}

/// Enforces connection `read_only` mode before sending SQL to the database.
pub fn check_read_only(sql: &str, read_only: bool) -> CoreResult<()> {
    if read_only && is_mutating_statement(sql) {
        return Err(CoreError::ReadOnlyViolation(
            "mutating SQL statements are blocked on a read-only connection".to_string(),
        ));
    }
    Ok(())
}

/// Sort direction for server-side grid header sorting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortDirection {
    Asc,
    Desc,
}

impl SortDirection {
    pub const fn as_sql(self) -> &'static str {
        match self {
            Self::Asc => "ASC",
            Self::Desc => "DESC",
        }
    }

    pub const fn toggled(self) -> Self {
        match self {
            Self::Asc => Self::Desc,
            Self::Desc => Self::Asc,
        }
    }
}

/// Server-side `ORDER BY` specification triggered by clicking a result grid column header.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SortClause {
    pub column: String,
    pub direction: SortDirection,
}

impl SortClause {
    pub fn new(column: impl Into<String>, direction: SortDirection) -> Self {
        Self {
            column: column.into(),
            direction,
        }
    }
}

/// Grid column sort specification preserving both display alias and underlying source column name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GridSortSpec {
    /// Display name or alias in the result set (e.g. `rev_id`).
    pub display_name: String,
    /// Underlying table column name when reported by the driver (e.g. `id`).
    pub original_name: Option<String>,
    pub direction: SortDirection,
}

impl GridSortSpec {
    pub fn from_column(col: &ColumnMeta, direction: SortDirection) -> Self {
        Self {
            display_name: col.name.to_string(),
            original_name: col
                .original_name
                .as_ref()
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string()),
            direction,
        }
    }

    /// Returns the column name shown in DBeaver-style menus (`Order by <original_name> ASC/DESC`).
    pub fn label_column(&self) -> &str {
        self.original_name
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(self.display_name.as_str())
    }
}

/// Rewrites a `SELECT` query to apply an optional SQL `WHERE` filter and/or server-side `ORDER BY`.
///
/// Wraps the base query in a derived table (`SELECT * FROM (...) AS _rbeaver_sub`) so that
/// arbitrary queries with joins, CTEs, aggregations, or existing `WHERE` clauses remain valid
/// across MySQL, MariaDB, and PostgreSQL.
pub fn rewrite_query_with_filter_and_sort(
    base_sql: &str,
    engine: EngineKind,
    filter_where: Option<&str>,
    sort: Option<&SortClause>,
) -> String {
    let trimmed = strip_trailing_semicolon(base_sql);
    let clean_filter = filter_where.map(str::trim).filter(|s| !s.is_empty());

    if clean_filter.is_none() && sort.is_none() {
        return trimmed.to_string();
    }

    let mut out = format!("SELECT * FROM ({trimmed}) AS _rbeaver_sub");
    if let Some(where_expr) = clean_filter {
        out.push_str(" WHERE (");
        out.push_str(where_expr);
        out.push(')');
    }
    if let Some(sort_clause) = sort {
        out.push_str(" ORDER BY ");
        out.push_str(&engine.quote_ident(&sort_clause.column));
        out.push(' ');
        out.push_str(sort_clause.direction.as_sql());
    }
    out
}

/// Rewrites a query for Data Grid server-side filtering, sorting (honoring aliased columns'
/// `original_name` just like DBeaver), and optional `LIMIT` / `OFFSET` pagination.
///
/// For simple single-`SELECT` queries (no top-level `UNION`, `GROUP BY`, `HAVING`, `LIMIT`,
/// `OFFSET`, or `FOR UPDATE`), this rewrites top-level `WHERE` / `ORDER BY` directly so that
/// sorting an aliased column like `SELECT rr.id AS rev_id FROM resume_revision rr` accurately
/// emits `ORDER BY "id" ASC` / ``ORDER BY `id` ASC``.
///
/// For complex queries (CTEs, `UNION`, aggregations, or queries with an existing `LIMIT`),
/// it safely wraps the base query in a derived table and orders by the outer projection name.
pub fn rewrite_query_for_grid(
    base_sql: &str,
    engine: EngineKind,
    filter_where: Option<&str>,
    sort: Option<&GridSortSpec>,
    limit: Option<usize>,
    offset: Option<u64>,
) -> String {
    let trimmed = strip_trailing_semicolon(base_sql);
    let clean_filter = filter_where.map(str::trim).filter(|s| !s.is_empty());
    let effective_offset = offset.filter(|&o| o > 0);

    if clean_filter.is_none() && sort.is_none() && limit.is_none() && effective_offset.is_none() {
        return trimmed.to_string();
    }

    // Attempt direct top-level rewrite for simple SELECT statements so `original_name` works
    // cleanly on aliased projections (e.g. `SELECT id AS rev_id FROM users`).
    if let Some(clauses) = analyze_simple_select(trimmed) {
        let head_end = clauses.order_by_start.unwrap_or(trimmed.len());
        let mut out = if let Some(where_expr) = clean_filter {
            if let Some((w_start, w_body_start)) = clauses.where_clause {
                let before_where = trimmed[..w_start].trim_end();
                let existing_where = trimmed[w_body_start..head_end].trim();
                format!("{before_where} WHERE ({existing_where}) AND ({where_expr})")
            } else {
                let prefix = trimmed[..head_end].trim_end();
                format!("{prefix} WHERE ({where_expr})")
            }
        } else {
            trimmed[..head_end].trim_end().to_string()
        };

        if let Some(sort_spec) = sort {
            out.push_str(" ORDER BY ");
            out.push_str(&engine.quote_ident(sort_spec.label_column()));
            out.push(' ');
            out.push_str(sort_spec.direction.as_sql());
        } else if let Some(order_start) = clauses.order_by_start {
            // Preserve existing ORDER BY when user only applied filter/pagination
            out.push(' ');
            out.push_str(trimmed[order_start..].trim());
        }

        append_limit_offset(&mut out, limit, effective_offset);
        return out;
    }

    // Fallback: derived table wrapper for CTEs, UNIONs, aggregations, or pre-limited queries.
    let mut out = format!("SELECT * FROM ({trimmed}) AS _rbeaver_sub");
    if let Some(where_expr) = clean_filter {
        out.push_str(" WHERE (");
        out.push_str(where_expr);
        out.push(')');
    }
    if let Some(sort_spec) = sort {
        out.push_str(" ORDER BY ");
        out.push_str(&engine.quote_ident(&sort_spec.display_name));
        out.push(' ');
        out.push_str(sort_spec.direction.as_sql());
    }
    append_limit_offset(&mut out, limit, effective_offset);
    out
}

fn append_limit_offset(out: &mut String, limit: Option<usize>, offset: Option<u64>) {
    if let Some(lim) = limit {
        out.push_str(&format!(" LIMIT {lim}"));
    }
    if let Some(off) = offset {
        out.push_str(&format!(" OFFSET {off}"));
    }
}

/// Result of attempting to inject a server-side `LIMIT (fetch_limit + 1)` into an
/// unbounded read-only `SELECT` query so the database never streams millions of rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundedQuerySql {
    /// Final SQL text to execute on the database server.
    pub sql: String,
    /// `true` if a `LIMIT` clause was appended by RBeaver.
    pub limit_applied: bool,
    /// `true` if `request.offset` was pushed down into SQL `OFFSET` (so the driver
    /// must NOT skip `offset` rows a second time while streaming).
    pub offset_applied: bool,
}

/// Appends `\nLIMIT <fetch_limit + 1>` (and optional `OFFSET <offset>`) to a read-only
/// `SELECT` or `WITH ... SELECT` statement that has no top-level `LIMIT`/`FETCH`/`INTO`/`FOR`/`LOCK`.
///
/// Leaving `fetch_limit == 0` or `fetch_limit == usize::MAX` skips rewriting.
/// Queries that already specify a top-level `LIMIT`, mutating statements/CTEs, `SHOW`,
/// `EXPLAIN`, `DESCRIBE`, `CALL`, etc. are returned untouched.
pub fn apply_fetch_limit_if_unbounded(
    sql: &str,
    _engine: EngineKind,
    fetch_limit: usize,
    offset: Option<u64>,
) -> BoundedQuerySql {
    if fetch_limit == 0 || fetch_limit == usize::MAX {
        return BoundedQuerySql {
            sql: sql.to_string(),
            limit_applied: false,
            offset_applied: false,
        };
    }

    let trimmed = strip_trailing_semicolon(sql);
    let Some((first_kw, _)) = next_sql_keyword(trimmed) else {
        return BoundedQuerySql {
            sql: sql.to_string(),
            limit_applied: false,
            offset_applied: false,
        };
    };

    if first_kw != "SELECT" && first_kw != "WITH" {
        return BoundedQuerySql {
            sql: sql.to_string(),
            limit_applied: false,
            offset_applied: false,
        };
    }

    if is_mutating_statement(trimmed) {
        return BoundedQuerySql {
            sql: sql.to_string(),
            limit_applied: false,
            offset_applied: false,
        };
    }

    // Scan top-level tokens (paren_depth == 0) to verify there is no existing
    // LIMIT / FETCH / INTO / FOR / LOCK clause.
    let bytes = trimmed.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut paren_depth = 0usize;

    while i < len {
        i = skip_ws_and_comments(bytes, i);
        if i >= len {
            break;
        }
        match bytes[i] {
            b'\'' => i = skip_quoted(bytes, i, b'\''),
            b'"' => i = skip_quoted(bytes, i, b'"'),
            b'`' => i = skip_backtick(bytes, i),
            b'$' => {
                if let Some(end) = try_skip_dollar_quoted(bytes, i) {
                    i = end;
                } else {
                    i += 1;
                }
            }
            b'(' => {
                paren_depth += 1;
                i += 1;
            }
            b')' => {
                paren_depth = paren_depth.saturating_sub(1);
                i += 1;
            }
            c if paren_depth == 0 && (c.is_ascii_alphabetic() || c == b'_') => {
                let start = i;
                let mut end = i + 1;
                while end < len && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
                    end += 1;
                }
                let kw = trimmed[start..end].to_ascii_uppercase();
                if matches!(kw.as_str(), "LIMIT" | "FETCH" | "INTO" | "FOR" | "LOCK") {
                    return BoundedQuerySql {
                        sql: sql.to_string(),
                        limit_applied: false,
                        offset_applied: false,
                    };
                }
                i = end;
            }
            _ => {
                i += 1;
            }
        }
    }

    let sql_limit = fetch_limit.saturating_add(1);
    let mut out = String::with_capacity(trimmed.len() + 32);
    out.push_str(trimmed);
    out.push_str(&format!("\nLIMIT {sql_limit}"));
    let effective_offset = offset.filter(|&o| o > 0);
    let offset_applied = if let Some(off) = effective_offset {
        out.push_str(&format!(" OFFSET {off}"));
        true
    } else {
        false
    };

    BoundedQuerySql {
        sql: out,
        limit_applied: true,
        offset_applied,
    }
}

/// Returns `true` if executing `sql` mutates connection-scoped session or transaction
/// state and must therefore run on the dedicated pinned `tx_conn` rather than a shared pool.
pub fn requires_pinned_session(sql: &str) -> bool {
    let Some((first_kw, rest)) = next_sql_keyword(sql) else {
        return false;
    };
    match first_kw.as_str() {
        "BEGIN" | "START" | "COMMIT" | "ROLLBACK" | "SAVEPOINT" | "RELEASE" | "SET" | "RESET"
        | "DISCARD" | "USE" | "LOCK" | "UNLOCK" | "PREPARE" | "EXECUTE" | "DEALLOCATE"
        | "DECLARE" | "FETCH" | "MOVE" | "CLOSE" => true,
        "CREATE" => next_sql_keyword(rest)
            .is_some_and(|(next_kw, _)| next_kw == "TEMP" || next_kw == "TEMPORARY"),
        _ => false,
    }
}

/// Detects whether a SQL statement explicitly opens (`Some(true)`) or closes (`Some(false)`)
/// a transaction block. `ROLLBACK TO [SAVEPOINT] ...` does NOT end the outer transaction.
pub fn transaction_boundary_transition(sql: &str) -> Option<bool> {
    let (first_kw, rest) = next_sql_keyword(sql)?;
    match first_kw.as_str() {
        "BEGIN" => Some(true),
        "START" => next_sql_keyword(rest)
            .filter(|(kw, _)| kw == "TRANSACTION")
            .map(|_| true),
        "COMMIT" => Some(false),
        "ROLLBACK" => {
            if let Some((next_kw, _)) = next_sql_keyword(rest)
                && (next_kw == "TO" || next_kw == "SAVEPOINT")
            {
                return None;
            }
            Some(false)
        }
        _ => None,
    }
}

struct SimpleSelectClauses {
    /// `(where_kw_start, where_body_start)`
    where_clause: Option<(usize, usize)>,
    order_by_start: Option<usize>,
}

/// Scans top-level SQL keywords of `sql`. Returns `Some(SimpleSelectClauses)` only when `sql`
/// is a single `SELECT ... FROM ...` without `UNION`/`INTERSECT`/`EXCEPT`/`GROUP BY`/`HAVING`/
/// `LIMIT`/`OFFSET`/`FOR`/`LOCK`/`INTO`.
fn analyze_simple_select(sql: &str) -> Option<SimpleSelectClauses> {
    let (first_kw, _) = next_sql_keyword(sql)?;
    if first_kw != "SELECT" {
        return None;
    }

    let bytes = sql.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut paren_depth = 0usize;
    let mut has_from = false;
    let mut where_clause: Option<(usize, usize)> = None;
    let mut order_by_start: Option<usize> = None;

    while i < len {
        i = skip_ws_and_comments(bytes, i);
        if i >= len {
            break;
        }
        match bytes[i] {
            b'\'' => i = skip_quoted(bytes, i, b'\''),
            b'"' => i = skip_quoted(bytes, i, b'"'),
            b'`' => i = skip_backtick(bytes, i),
            b'$' => {
                if let Some(end) = try_skip_dollar_quoted(bytes, i) {
                    i = end;
                } else {
                    i += 1;
                }
            }
            b'(' => {
                paren_depth += 1;
                i += 1;
            }
            b')' => {
                paren_depth = paren_depth.saturating_sub(1);
                i += 1;
            }
            c if paren_depth == 0 && (c.is_ascii_alphabetic() || c == b'_') => {
                let kw_start = i;
                let mut end = i + 1;
                while end < len && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
                    end += 1;
                }
                let kw = sql[kw_start..end].to_ascii_uppercase();
                match kw.as_str() {
                    "FROM" => {
                        has_from = true;
                    }
                    "WHERE" => {
                        if where_clause.is_none() {
                            where_clause = Some((kw_start, end));
                        }
                    }
                    "ORDER" => {
                        // Verify followed by BY
                        let next_pos = skip_ws_and_comments(bytes, end);
                        if next_pos + 2 <= len
                            && sql[next_pos..next_pos + 2].eq_ignore_ascii_case("BY")
                            && (next_pos + 2 == len
                                || !(bytes[next_pos + 2].is_ascii_alphanumeric()
                                    || bytes[next_pos + 2] == b'_'))
                        {
                            order_by_start = Some(kw_start);
                        }
                    }
                    "UNION" | "INTERSECT" | "EXCEPT" | "GROUP" | "HAVING" | "LIMIT" | "OFFSET"
                    | "FETCH" | "FOR" | "LOCK" | "INTO" => {
                        return None;
                    }
                    _ => {}
                }
                i = end;
            }
            _ => {
                i += 1;
            }
        }
    }

    if !has_from {
        return None;
    }

    Some(SimpleSelectClauses {
        where_clause,
        order_by_start,
    })
}

/// Infers a DBeaver-style result tab title such as `resume_revision 1` from column metadata
/// or the query's `FROM` table, falling back to `Result <index>`.
pub fn infer_result_tab_title(sql: &str, columns: &[ColumnMeta], index: usize) -> String {
    if let Some(table) = infer_source_table_name(sql, columns) {
        format!("{table} {index}")
    } else {
        format!("Result {index}")
    }
}

/// Extracts the primary source table name from `ColumnMeta::source_table` or from `FROM <table>`.
pub fn infer_source_table_name(sql: &str, columns: &[ColumnMeta]) -> Option<String> {
    if let Some(tbl) = columns
        .iter()
        .filter_map(|c| c.source_table.as_deref())
        .find(|s| !s.is_empty())
    {
        return Some(tbl.to_string());
    }

    // Fallback: extract first table identifier after top-level `FROM`
    let bytes = sql.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut paren_depth = 0usize;

    while i < len {
        i = skip_ws_and_comments(bytes, i);
        if i >= len {
            break;
        }
        match bytes[i] {
            b'\'' => i = skip_quoted(bytes, i, b'\''),
            b'"' => i = skip_quoted(bytes, i, b'"'),
            b'`' => i = skip_backtick(bytes, i),
            b'(' => {
                paren_depth += 1;
                i += 1;
            }
            b')' => {
                paren_depth = paren_depth.saturating_sub(1);
                i += 1;
            }
            c if paren_depth == 0 && (c.is_ascii_alphabetic() || c == b'_') => {
                let start = i;
                let mut end = i + 1;
                while end < len && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
                    end += 1;
                }
                if sql[start..end].eq_ignore_ascii_case("FROM") {
                    let after = skip_ws_and_comments(bytes, end);
                    if after < len && bytes[after] != b'(' {
                        return extract_table_ident(&sql[after..]);
                    }
                }
                i = end;
            }
            _ => i += 1,
        }
    }
    None
}

fn extract_table_ident(rest: &str) -> Option<String> {
    let mut s = rest.trim_start();
    let mut last_part = String::new();
    loop {
        if s.is_empty() {
            break;
        }
        let (part, next) = if let Some(after_q) = s.strip_prefix('"') {
            let end = after_q.find('"')?;
            (&after_q[..end], &after_q[end + 1..])
        } else if let Some(after_q) = s.strip_prefix('`') {
            let end = after_q.find('`')?;
            (&after_q[..end], &after_q[end + 1..])
        } else {
            let end = s
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(s.len());
            if end == 0 {
                break;
            }
            (&s[..end], &s[end..])
        };
        last_part = part.to_string();
        let next_trimmed = next.trim_start();
        if let Some(after_dot) = next_trimmed.strip_prefix('.') {
            s = after_dot.trim_start();
        } else {
            break;
        }
    }
    if last_part.is_empty() {
        None
    } else {
        Some(last_part)
    }
}

fn strip_trailing_semicolon(sql: &str) -> &str {
    let mut s = sql.trim();
    while let Some(without) = s.strip_suffix(';') {
        s = without.trim_end();
    }
    s
}

fn build_span(input: &str, raw_start: usize, raw_end: usize) -> Option<SqlStatementSpan> {
    let slice = &input[raw_start..raw_end];
    let trimmed_start_offset = slice.len() - slice.trim_start().len();
    let trimmed_end_offset = slice.trim_end().len();

    if trimmed_start_offset >= trimmed_end_offset {
        return None;
    }

    let start_byte = raw_start + trimmed_start_offset;
    let end_byte = raw_start + trimmed_end_offset;
    let sql = &input[start_byte..end_byte];

    // Skip segments that contain only comments and whitespace.
    if next_sql_keyword(sql).is_none() && !has_non_comment_content(sql) {
        return None;
    }

    Some(SqlStatementSpan {
        sql: sql.to_string(),
        start_byte,
        end_byte,
    })
}

fn has_non_comment_content(sql: &str) -> bool {
    let bytes = sql.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        i = skip_ws_and_comments(bytes, i);
        if i < bytes.len() {
            return true;
        }
    }
    false
}

fn skip_quoted(bytes: &[u8], start: usize, quote: u8) -> usize {
    let mut i = start + 1;
    let len = bytes.len();
    while i < len {
        if bytes[i] == b'\\' && i + 1 < len {
            i += 2;
            continue;
        }
        if bytes[i] == quote {
            if i + 1 < len && bytes[i + 1] == quote {
                i += 2;
                continue;
            }
            return i + 1;
        }
        i += 1;
    }
    len
}

fn skip_backtick(bytes: &[u8], start: usize) -> usize {
    let mut i = start + 1;
    let len = bytes.len();
    while i < len {
        if bytes[i] == b'`' {
            if i + 1 < len && bytes[i + 1] == b'`' {
                i += 2;
                continue;
            }
            return i + 1;
        }
        i += 1;
    }
    len
}

fn try_skip_dollar_quoted(bytes: &[u8], start: usize) -> Option<usize> {
    let len = bytes.len();
    // Match `$tag$` where tag is empty or [A-Za-z_][A-Za-z0-9_]*
    let mut j = start + 1;
    if j < len && bytes[j] != b'$' {
        if !(bytes[j].is_ascii_alphabetic() || bytes[j] == b'_') {
            return None;
        }
        j += 1;
        while j < len && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
            j += 1;
        }
    }
    if j >= len || bytes[j] != b'$' {
        return None;
    }
    let tag = &bytes[start..=j];
    let mut i = j + 1;
    while i + tag.len() <= len {
        if &bytes[i..i + tag.len()] == tag {
            return Some(i + tag.len());
        }
        i += 1;
    }
    Some(len)
}

fn skip_line_comment(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

fn skip_block_comment(bytes: &[u8], mut i: usize) -> usize {
    let mut depth = 1usize;
    let len = bytes.len();
    while i < len && depth > 0 {
        if bytes[i] == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            depth += 1;
            i += 2;
        } else if bytes[i] == b'*' && i + 1 < len && bytes[i + 1] == b'/' {
            depth -= 1;
            i += 2;
        } else {
            i += 1;
        }
    }
    i
}

fn skip_ws_and_comments(bytes: &[u8], mut i: usize) -> usize {
    let len = bytes.len();
    while i < len {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
        } else if bytes[i] == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
            i = skip_line_comment(bytes, i + 2);
        } else if bytes[i] == b'#' {
            i = skip_line_comment(bytes, i + 1);
        } else if bytes[i] == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i = skip_block_comment(bytes, i + 2);
        } else {
            break;
        }
    }
    i
}

fn next_sql_keyword(sql: &str) -> Option<(String, &str)> {
    let bytes = sql.as_bytes();
    let i = skip_ws_and_comments(bytes, 0);
    if i >= bytes.len() {
        return None;
    }
    if !(bytes[i].is_ascii_alphabetic() || bytes[i] == b'_') {
        return None;
    }
    let mut end = i + 1;
    while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
        end += 1;
    }
    Some((sql[i..end].to_ascii_uppercase(), &sql[end..]))
}

fn is_mutating_keyword(kw: &str) -> bool {
    matches!(
        kw,
        "INSERT"
            | "UPDATE"
            | "DELETE"
            | "REPLACE"
            | "DROP"
            | "ALTER"
            | "TRUNCATE"
            | "CREATE"
            | "GRANT"
            | "REVOKE"
            | "MERGE"
            | "RENAME"
            | "LOCK"
            | "CALL"
            | "DO"
    )
}

/// Scans past CTE definitions (`WITH [RECURSIVE] name AS (...) [, ...]`) at parenthesis depth 0
/// and checks whether the main statement keyword is mutating.
fn cte_contains_mutating_main_statement(rest: &str) -> bool {
    let bytes = rest.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut paren_depth = 0usize;

    while i < len {
        i = skip_ws_and_comments(bytes, i);
        if i >= len {
            break;
        }
        match bytes[i] {
            b'\'' => i = skip_quoted(bytes, i, b'\''),
            b'"' => i = skip_quoted(bytes, i, b'"'),
            b'`' => i = skip_backtick(bytes, i),
            b'$' => {
                if let Some(end) = try_skip_dollar_quoted(bytes, i) {
                    i = end;
                } else {
                    i += 1;
                }
            }
            b'(' => {
                paren_depth += 1;
                i += 1;
            }
            b')' => {
                paren_depth = paren_depth.saturating_sub(1);
                i += 1;
            }
            c if paren_depth == 0 && (c.is_ascii_alphabetic() || c == b'_') => {
                let mut end = i + 1;
                while end < len && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
                    end += 1;
                }
                let kw = rest[i..end].to_ascii_uppercase();
                if is_mutating_keyword(&kw) {
                    return true;
                }
                if kw == "SELECT" || kw == "VALUES" || kw == "TABLE" {
                    return false;
                }
                i = end;
            }
            _ => {
                i += 1;
            }
        }
    }

    false
}

/// Optional 1-based line/column or character offset parsed from a database error message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SqlErrorLocation {
    /// 1-based line number within the executed SQL statement, if reported.
    pub line: Option<usize>,
    /// 1-based character/column offset within the line, if reported.
    pub column: Option<usize>,
    /// 1-based character position from the start of the executed SQL statement (e.g. Postgres).
    pub char_position: Option<usize>,
}

/// Best-effort parser that extracts line/position hints from MySQL/MariaDB and PostgreSQL errors.
///
/// Recognizes common formats such as:
/// - MySQL/MariaDB: `... near '...' at line 3`
/// - PostgreSQL: `LINE 2: ...`, `position: 42`, `character 17`
pub fn extract_error_location(error_message: &str) -> Option<SqlErrorLocation> {
    let mut line: Option<usize> = None;
    let mut char_position: Option<usize> = None;
    let lower = error_message.to_ascii_lowercase();

    // MySQL/MariaDB: "at line <N>"
    if let Some(idx) = lower.find("at line ") {
        line = parse_leading_usize(&error_message[idx + "at line ".len()..]);
    }
    // PostgreSQL: "line <N>:"
    if line.is_none()
        && let Some(idx) = lower.find("line ")
    {
        let after = &error_message[idx + "line ".len()..];
        if let Some(n) = parse_leading_usize(after) {
            line = Some(n);
        }
    }
    // PostgreSQL: "position: <N>" or "position <N>"
    if let Some(idx) = lower.find("position") {
        let after = error_message[idx + "position".len()..].trim_start_matches([':', ' ']);
        char_position = parse_leading_usize(after);
    }

    if line.is_none() && char_position.is_none() {
        return None;
    }

    Some(SqlErrorLocation {
        line,
        column: None,
        char_position,
    })
}

fn parse_leading_usize(s: &str) -> Option<usize> {
    let digits: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse::<usize>().ok().filter(|&n| n > 0)
}

/// Basic, string- and comment-safe SQL formatter for the SQL Editor toolbar.
///
/// Uppercases common SQL keywords and inserts clean line breaks before major top-level clauses
/// (`SELECT`, `FROM`, `WHERE`, `JOIN`, `GROUP BY`, `HAVING`, `ORDER BY`, `LIMIT`, `OFFSET`,
/// `UNION`, `SET`, `VALUES`) while preserving string literals, quoted identifiers, and comments.
pub fn format_sql(input: &str) -> String {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    #[derive(Debug)]
    enum Tok {
        Word(String),
        Raw(String),
        Comment(String),
        Comma,
        Semicolon,
        LParen,
        RParen,
        Symbol(char),
    }

    let bytes = trimmed.as_bytes();
    let len = bytes.len();
    let mut tokens = Vec::new();
    let mut i = 0usize;

    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        match b {
            b'\'' => {
                let end = skip_quoted(bytes, i, b'\'');
                tokens.push(Tok::Raw(trimmed[i..end].to_string()));
                i = end;
            }
            b'"' => {
                let end = skip_quoted(bytes, i, b'"');
                tokens.push(Tok::Raw(trimmed[i..end].to_string()));
                i = end;
            }
            b'`' => {
                let end = skip_backtick(bytes, i);
                tokens.push(Tok::Raw(trimmed[i..end].to_string()));
                i = end;
            }
            b'$' => {
                if let Some(end) = try_skip_dollar_quoted(bytes, i) {
                    tokens.push(Tok::Raw(trimmed[i..end].to_string()));
                    i = end;
                } else {
                    tokens.push(Tok::Symbol('$'));
                    i += 1;
                }
            }
            b'-' if i + 1 < len && bytes[i + 1] == b'-' => {
                let end = skip_line_comment(bytes, i + 2);
                tokens.push(Tok::Comment(trimmed[i..end].trim_end().to_string()));
                i = end;
            }
            b'#' => {
                let end = skip_line_comment(bytes, i + 1);
                tokens.push(Tok::Comment(trimmed[i..end].trim_end().to_string()));
                i = end;
            }
            b'/' if i + 1 < len && bytes[i + 1] == b'*' => {
                let end = skip_block_comment(bytes, i + 2);
                tokens.push(Tok::Comment(trimmed[i..end].to_string()));
                i = end;
            }
            b',' => {
                tokens.push(Tok::Comma);
                i += 1;
            }
            b';' => {
                tokens.push(Tok::Semicolon);
                i += 1;
            }
            b'(' => {
                tokens.push(Tok::LParen);
                i += 1;
            }
            b')' => {
                tokens.push(Tok::RParen);
                i += 1;
            }
            c if c.is_ascii_alphabetic() || c == b'_' => {
                let mut end = i + 1;
                while end < len && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
                    end += 1;
                }
                tokens.push(Tok::Word(trimmed[i..end].to_string()));
                i = end;
            }
            c if c.is_ascii_digit() => {
                let mut end = i + 1;
                while end < len && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'.') {
                    end += 1;
                }
                tokens.push(Tok::Raw(trimmed[i..end].to_string()));
                i = end;
            }
            _ => {
                let ch = trimmed[i..].chars().next().unwrap_or(' ');
                tokens.push(Tok::Symbol(ch));
                i += ch.len_utf8();
            }
        }
    }

    let mut out = String::with_capacity(trimmed.len() + 32);
    let mut paren_depth = 0usize;
    let mut prev_was_dot = false;
    let mut prev_was_open_paren = false;
    let mut idx = 0usize;

    while idx < tokens.len() {
        match &tokens[idx] {
            Tok::Comment(c) => {
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
                out.push_str(c);
                out.push('\n');
                prev_was_dot = false;
                prev_was_open_paren = false;
                idx += 1;
            }
            Tok::Semicolon => {
                let trimmed_len = out.trim_end_matches(' ').len();
                out.truncate(trimmed_len);
                out.push(';');
                if idx + 1 < tokens.len() {
                    out.push_str("\n\n");
                }
                prev_was_dot = false;
                prev_was_open_paren = false;
                idx += 1;
            }
            Tok::Comma => {
                let trimmed_len = out.trim_end_matches(' ').len();
                out.truncate(trimmed_len);
                out.push_str(", ");
                prev_was_dot = false;
                prev_was_open_paren = false;
                idx += 1;
            }
            Tok::LParen => {
                // Keep function calls like `COUNT(` snug, add space after keywords like `IN (`.
                if !out.is_empty()
                    && !out.ends_with([' ', '\n', '('])
                    && matches!(tokens.get(idx.wrapping_sub(1)), Some(Tok::Word(w)) if is_sql_keyword(&w.to_ascii_uppercase()) && !is_sql_function_keyword(&w.to_ascii_uppercase()))
                {
                    out.push(' ');
                }
                out.push('(');
                paren_depth += 1;
                prev_was_dot = false;
                prev_was_open_paren = true;
                idx += 1;
            }
            Tok::RParen => {
                let trimmed_len = out.trim_end_matches(' ').len();
                out.truncate(trimmed_len);
                out.push(')');
                paren_depth = paren_depth.saturating_sub(1);
                prev_was_dot = false;
                prev_was_open_paren = false;
                idx += 1;
            }
            Tok::Symbol(ch) => {
                let ch = *ch;
                if ch == '.' || ch == ':' {
                    let trimmed_len = out.trim_end_matches(' ').len();
                    out.truncate(trimmed_len);
                    out.push(ch);
                    prev_was_dot = ch == '.';
                } else {
                    // Combine two-char operators like `!=`, `<>`, `<=`, `>=`, `||`, `::`.
                    let is_second_of_pair = matches!(
                        (out.chars().last(), ch),
                        (Some('<' | '>' | '!' | ':' | '|'), '=' | '>' | ':' | '|')
                    );
                    if !is_second_of_pair && !out.is_empty() && !out.ends_with([' ', '\n', '(']) {
                        out.push(' ');
                    }
                    out.push(ch);
                    prev_was_dot = false;
                }
                prev_was_open_paren = false;
                idx += 1;
            }
            Tok::Raw(raw) => {
                if !prev_was_dot
                    && !prev_was_open_paren
                    && !out.is_empty()
                    && !out.ends_with([' ', '\n', '(', '.', ':'])
                {
                    out.push(' ');
                }
                out.push_str(raw);
                prev_was_dot = false;
                prev_was_open_paren = false;
                idx += 1;
            }
            Tok::Word(word) => {
                let upper = word.to_ascii_uppercase();
                let next_upper = match tokens.get(idx + 1) {
                    Some(Tok::Word(nw)) => Some(nw.to_ascii_uppercase()),
                    _ => None,
                };

                // Detect two-word top-level clauses (GROUP BY, ORDER BY, LEFT JOIN, etc.).
                let multi_clause = if paren_depth == 0 && !prev_was_dot {
                    match (upper.as_str(), next_upper.as_deref()) {
                        ("GROUP", Some("BY")) => Some("GROUP BY"),
                        ("ORDER", Some("BY")) => Some("ORDER BY"),
                        ("LEFT", Some("JOIN")) => Some("LEFT JOIN"),
                        ("RIGHT", Some("JOIN")) => Some("RIGHT JOIN"),
                        ("INNER", Some("JOIN")) => Some("INNER JOIN"),
                        ("OUTER", Some("JOIN")) => Some("OUTER JOIN"),
                        ("FULL", Some("JOIN")) => Some("FULL JOIN"),
                        ("CROSS", Some("JOIN")) => Some("CROSS JOIN"),
                        ("UNION", Some("ALL")) => Some("UNION ALL"),
                        _ => None,
                    }
                } else {
                    None
                };

                if let Some(clause) = multi_clause {
                    if !out.is_empty() && !out.ends_with('\n') {
                        let trimmed_len = out.trim_end_matches(' ').len();
                        out.truncate(trimmed_len);
                        out.push('\n');
                    }
                    out.push_str(clause);
                    prev_was_dot = false;
                    prev_was_open_paren = false;
                    idx += 2;
                    continue;
                }

                let is_newline_clause = paren_depth == 0
                    && !prev_was_dot
                    && matches!(
                        upper.as_str(),
                        "SELECT"
                            | "FROM"
                            | "WHERE"
                            | "JOIN"
                            | "HAVING"
                            | "LIMIT"
                            | "OFFSET"
                            | "UNION"
                            | "SET"
                            | "VALUES"
                            | "RETURNING"
                    );

                let is_indented_clause =
                    paren_depth == 0 && !prev_was_dot && matches!(upper.as_str(), "AND" | "OR");

                if is_newline_clause {
                    if !out.is_empty() && !out.ends_with('\n') {
                        let trimmed_len = out.trim_end_matches(' ').len();
                        out.truncate(trimmed_len);
                        out.push('\n');
                    }
                    out.push_str(&upper);
                } else if is_indented_clause {
                    if !out.is_empty() && !out.ends_with('\n') {
                        let trimmed_len = out.trim_end_matches(' ').len();
                        out.truncate(trimmed_len);
                        out.push('\n');
                    }
                    out.push_str("  ");
                    out.push_str(&upper);
                } else {
                    if !prev_was_dot
                        && !prev_was_open_paren
                        && !out.is_empty()
                        && !out.ends_with([' ', '\n', '(', '.', ':'])
                    {
                        out.push(' ');
                    }
                    if !prev_was_dot && is_sql_keyword(&upper) {
                        out.push_str(&upper);
                    } else {
                        out.push_str(word);
                    }
                }

                prev_was_dot = false;
                prev_was_open_paren = false;
                idx += 1;
            }
        }
    }

    out.trim().to_string()
}

fn is_sql_keyword(kw: &str) -> bool {
    matches!(
        kw,
        "SELECT"
            | "DISTINCT"
            | "FROM"
            | "WHERE"
            | "AND"
            | "OR"
            | "NOT"
            | "IN"
            | "IS"
            | "NULL"
            | "TRUE"
            | "FALSE"
            | "AS"
            | "ON"
            | "USING"
            | "JOIN"
            | "LEFT"
            | "RIGHT"
            | "INNER"
            | "OUTER"
            | "FULL"
            | "CROSS"
            | "GROUP"
            | "BY"
            | "HAVING"
            | "ORDER"
            | "ASC"
            | "DESC"
            | "LIMIT"
            | "OFFSET"
            | "UNION"
            | "ALL"
            | "INSERT"
            | "INTO"
            | "VALUES"
            | "UPDATE"
            | "SET"
            | "DELETE"
            | "CREATE"
            | "ALTER"
            | "DROP"
            | "TABLE"
            | "VIEW"
            | "INDEX"
            | "WITH"
            | "RECURSIVE"
            | "CASE"
            | "WHEN"
            | "THEN"
            | "ELSE"
            | "END"
            | "LIKE"
            | "ILIKE"
            | "BETWEEN"
            | "EXISTS"
            | "RETURNING"
            | "PRIMARY"
            | "KEY"
            | "FOREIGN"
            | "REFERENCES"
            | "DEFAULT"
            | "CONSTRAINT"
            | "COUNT"
            | "SUM"
            | "AVG"
            | "MIN"
            | "MAX"
            | "COALESCE"
    )
}

fn is_sql_function_keyword(kw: &str) -> bool {
    matches!(kw, "COUNT" | "SUM" | "AVG" | "MIN" | "MAX" | "COALESCE")
}

#[cfg(test)]
mod format_and_error_tests {
    use super::*;

    #[test]
    fn formats_basic_select_query() {
        let raw = "select id, name from users u left join orders o on o.user_id = u.id where u.active = true and o.total > 100 order by u.id desc limit 50;";
        let formatted = format_sql(raw);
        assert_eq!(
            formatted,
            "SELECT id, name\nFROM users u\nLEFT JOIN orders o ON o.user_id = u.id\nWHERE u.active = TRUE\n  AND o.total > 100\nORDER BY u.id DESC\nLIMIT 50;"
        );
    }

    #[test]
    fn preserves_string_literals_and_comments() {
        let raw = "-- fetch users\nselect 'from where' as msg, count(*) from users;";
        let formatted = format_sql(raw);
        assert!(formatted.contains("-- fetch users"));
        assert!(formatted.contains("'from where'"));
        assert!(formatted.contains("COUNT(*)"));
    }

    #[test]
    fn extracts_mysql_and_postgres_error_locations() {
        let mysql_err =
            "You have an error in your SQL syntax; check the manual near 'FORM users' at line 4";
        let loc = extract_error_location(mysql_err).expect("should parse mysql line");
        assert_eq!(loc.line, Some(4));

        let pg_err = "syntax error at or near \"FORM\"\nLINE 2: FORM users\nposition: 18";
        let loc = extract_error_location(pg_err).expect("should parse postgres line and position");
        assert_eq!(loc.line, Some(2));
        assert_eq!(loc.char_position, Some(18));

        assert_eq!(extract_error_location("connection reset by peer"), None);
    }

    #[test]
    fn bounds_unbounded_select_and_preserves_explicit_limits() {
        let b1 = apply_fetch_limit_if_unbounded(
            "SELECT * FROM `seeker`.`seeker`;",
            EngineKind::MySql,
            200,
            None,
        );
        assert!(b1.limit_applied);
        assert!(!b1.offset_applied);
        assert_eq!(b1.sql, "SELECT * FROM `seeker`.`seeker`\nLIMIT 201");

        // Trailing line comment must not swallow LIMIT
        let b_comment = apply_fetch_limit_if_unbounded(
            "SELECT * FROM seeker.seeker -- huge table",
            EngineKind::MySql,
            200,
            Some(400),
        );
        assert!(b_comment.limit_applied);
        assert!(b_comment.offset_applied);
        assert_eq!(
            b_comment.sql,
            "SELECT * FROM seeker.seeker -- huge table\nLIMIT 201 OFFSET 400"
        );

        // Explicit top-level LIMIT is preserved untouched
        let b2 = apply_fetch_limit_if_unbounded(
            "SELECT * FROM users LIMIT 50",
            EngineKind::MySql,
            200,
            None,
        );
        assert!(!b2.limit_applied);
        assert_eq!(b2.sql, "SELECT * FROM users LIMIT 50");

        // FETCH FIRST is preserved untouched
        let b_fetch = apply_fetch_limit_if_unbounded(
            "SELECT * FROM users FETCH FIRST 10 ROWS ONLY",
            EngineKind::PostgreSql,
            200,
            None,
        );
        assert!(!b_fetch.limit_applied);

        // Subquery LIMIT inside parentheses does NOT prevent outer LIMIT
        let b_cte = apply_fetch_limit_if_unbounded(
            "WITH top_u AS (SELECT id FROM users LIMIT 10) SELECT * FROM top_u",
            EngineKind::PostgreSql,
            200,
            None,
        );
        assert!(b_cte.limit_applied);
        assert!(b_cte.sql.ends_with("\nLIMIT 201"));

        // Mutating CTE, FOR UPDATE, INTO, SHOW, EXPLAIN, CALL are never rewritten
        for sql in [
            "WITH d AS (SELECT 1) DELETE FROM users WHERE id = 1",
            "SELECT * FROM users FOR UPDATE",
            "SELECT * INTO OUTFILE '/tmp/a' FROM users",
            "SHOW TABLES",
            "EXPLAIN SELECT * FROM users",
            "CALL my_proc()",
            "UPDATE users SET active = 1",
        ] {
            let res = apply_fetch_limit_if_unbounded(sql, EngineKind::MySql, 200, None);
            assert!(!res.limit_applied, "should not rewrite: {sql}");
            assert_eq!(res.sql, sql);
        }

        // usize::MAX skips rewriting
        let b_max = apply_fetch_limit_if_unbounded(
            "SELECT * FROM users",
            EngineKind::MySql,
            usize::MAX,
            None,
        );
        assert!(!b_max.limit_applied);
    }

    #[test]
    fn identifies_pinned_session_and_tx_boundaries() {
        assert!(requires_pinned_session("BEGIN"));
        assert!(requires_pinned_session("START TRANSACTION"));
        assert!(requires_pinned_session("COMMIT"));
        assert!(requires_pinned_session("ROLLBACK"));
        assert!(requires_pinned_session("ROLLBACK TO SAVEPOINT sp1"));
        assert!(requires_pinned_session("SET autocommit = 0"));
        assert!(requires_pinned_session("CREATE TEMPORARY TABLE tmp (id INT)"));
        assert!(requires_pinned_session("CREATE TEMP TABLE tmp (id INT)"));
        assert!(!requires_pinned_session("SELECT * FROM users"));
        assert!(!requires_pinned_session("CREATE TABLE users (id INT)"));
        assert!(!requires_pinned_session("INSERT INTO users VALUES (1)"));

        assert_eq!(transaction_boundary_transition("BEGIN"), Some(true));
        assert_eq!(
            transaction_boundary_transition("START TRANSACTION"),
            Some(true)
        );
        assert_eq!(transaction_boundary_transition("COMMIT"), Some(false));
        assert_eq!(transaction_boundary_transition("ROLLBACK"), Some(false));
        assert_eq!(
            transaction_boundary_transition("ROLLBACK TO SAVEPOINT sp1"),
            None
        );
        assert_eq!(transaction_boundary_transition("SELECT 1"), None);
    }
}
