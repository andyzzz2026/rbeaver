//! Fault-tolerant SQL lexer, clause context classifier, and forward-looking scope resolver
//! (tables, aliases, CTEs, and aliased subqueries).

use std::ops::Range;

use crate::config::EngineKind;
use crate::sql::statement_at_cursor;

/// A single lexical token produced by the fault-tolerant SQL scanner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqlToken {
    pub kind: TokenKind,
    /// Raw text slice from the statement.
    pub text: String,
    /// Byte span in the *active statement*.
    pub range: Range<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    Word,
    QuotedIdent,
    Number,
    StringLiteral,
    Dot,
    DoubleColon,
    Comma,
    LParen,
    RParen,
    Star,
    Operator,
    Semicolon,
}

impl SqlToken {
    pub fn unquoted_ident(&self) -> String {
        match self.kind {
            TokenKind::QuotedIdent => self
                .text
                .trim_matches(|c| c == '`' || c == '"')
                .to_string(),
            _ => self.text.clone(),
        }
    }

    pub fn is_word_ci(&self, kw: &str) -> bool {
        self.kind == TokenKind::Word && self.text.eq_ignore_ascii_case(kw)
    }
}

/// A table/view/CTE/subquery reference visible in the current SQL statement's scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableBinding {
    /// Explicit schema/database qualifier if specified (e.g. `seeker` in `seeker.resume_revision`).
    pub schema: Option<String>,
    /// Underlying table, view, or CTE name (or `"<subquery>"` for inline subqueries).
    pub table: String,
    /// Alias if provided (e.g. `rr`).
    pub alias: Option<String>,
    /// Projected columns if this binding comes from a CTE or aliased subquery.
    pub projected_columns: Option<Vec<String>>,
    /// True when this binding came from a `JOIN` clause.
    pub is_join: bool,
}

impl TableBinding {
    /// The qualifier name used to address columns of this binding (alias if present, else table name).
    pub fn effective_name(&self) -> &str {
        self.alias.as_deref().unwrap_or(&self.table)
    }
}

/// Collected table/alias/CTE bindings for the active SQL statement.
#[derive(Debug, Clone, Default)]
pub struct QueryScope {
    pub tables: Vec<TableBinding>,
    /// CTE definitions (`WITH cte AS (...)`): `(cte_name, projected_columns)`.
    pub ctes: Vec<(String, Vec<String>)>,
}

impl QueryScope {
    /// Resolves a qualifier (alias or table name) case-insensitively to its [`TableBinding`].
    pub fn resolve_qualifier(&self, qualifier: &str) -> Option<&TableBinding> {
        let q = qualifier.trim_matches(|c| c == '`' || c == '"');
        // Prefer exact alias match first, then table name match.
        self.tables
            .iter()
            .find(|b| {
                b.alias
                    .as_deref()
                    .is_some_and(|a| a.eq_ignore_ascii_case(q))
            })
            .or_else(|| {
                self.tables
                    .iter()
                    .find(|b| b.table.eq_ignore_ascii_case(q))
            })
    }

    /// Finds a CTE's projected column names by name (case-insensitive).
    pub fn cte_columns(&self, name: &str) -> Option<&[String]> {
        self.ctes
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, cols)| cols.as_slice())
    }
}

/// Expected SQL completion context at the cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SqlContext {
    /// Cursor is inside a string literal or comment — suppress completions.
    InsideStringOrComment,
    /// Beginning of a SQL statement (`SELECT`, `WITH`, `INSERT`, `SHOW`, ...).
    StatementStart,
    /// Inside a `SELECT` item list where a column/expression/function is expected.
    SelectList,
    /// Immediately after a `SELECT` expression (`select * fr|`, `select id fr|`) where `FROM` / `AS` is expected.
    AfterSelectExpr,
    /// Expecting a table/view/database/schema reference (`FROM`, `JOIN`, `UPDATE`, `INTO`, ...).
    TableReference,
    /// Inside `JOIN ... ON <cursor>` — suggest smart FK join predicates + columns.
    JoinOn,
    /// Expecting a qualified member after dot(s), e.g. `seeker.` or `rr.` or `seeker.users.`.
    QualifiedMember {
        /// Identifier chain before the final `.` (e.g. `["seeker"]` or `["seeker", "users"]`).
        chain: Vec<String>,
        /// True when the dot appears inside a table-reference position (`FROM seeker.|`).
        in_table_position: bool,
    },
    /// Inside `WHERE`, `HAVING`, `AND`/`OR`, or the Data Grid SQL Filter Bar.
    WhereOrFilter,
    /// Inside `GROUP BY` or `ORDER BY`.
    GroupOrOrderBy,
    /// Inside `INSERT INTO [schema.]table (<cursor>)`.
    InsertColumns {
        schema: Option<String>,
        table: String,
    },
    /// Inside `UPDATE [schema.]table SET <cursor>`.
    UpdateSet {
        schema: Option<String>,
        table: String,
    },
    /// After `::` in PostgreSQL (`col::js|`).
    TypeCast,
}

/// Complete analysis of the SQL editor buffer around the cursor.
#[derive(Debug, Clone)]
pub struct AnalyzedQuery {
    pub context: SqlContext,
    /// The typed partial word right before the cursor (empty right after `.` or whitespace).
    pub prefix: String,
    /// Byte range in the *full* editor buffer that accepting a completion should replace.
    pub replace_range: Range<usize>,
    /// All tables, aliases, CTEs, and subqueries resolved across the active statement.
    pub scope: QueryScope,
    /// Dominant keyword casing observed in the active statement (`Some(true)` = uppercase, `Some(false)` = lowercase).
    pub statement_prefers_uppercase: Option<bool>,
}

/// Analyzes `full_sql` at `cursor_byte` for SQL autocomplete.
///
/// When `filter_mode` is `true` (used by the Data Grid SQL Filter Bar), the input is treated
/// as a `WHERE` expression even without a leading `SELECT`/`WHERE` clause.
pub fn analyze_sql_at_cursor(
    full_sql: &str,
    cursor_byte: usize,
    engine: EngineKind,
    filter_mode: bool,
) -> AnalyzedQuery {
    let clamped_cursor = clamp_to_char_boundary(full_sql, cursor_byte);

    // Isolate the active statement (unless in filter_mode where the entire input is a WHERE expr).
    let (stmt_sql, stmt_start) = if filter_mode {
        (full_sql, 0usize)
    } else if let Some(span) = statement_at_cursor(full_sql, clamped_cursor) {
        if clamped_cursor >= span.start_byte && clamped_cursor <= span.end_byte {
            (&full_sql[span.start_byte..span.end_byte], span.start_byte)
        } else {
            // Cursor is in blank space after a semicolon or before any statement.
            let local_start = find_current_statement_start(full_sql, clamped_cursor);
            (&full_sql[local_start..clamped_cursor], local_start)
        }
    } else {
        (full_sql, 0usize)
    };

    let local_cursor = clamped_cursor.saturating_sub(stmt_start).min(stmt_sql.len());

    // Check if cursor is inside a string literal or comment.
    if is_inside_string_or_comment(stmt_sql, local_cursor) {
        return AnalyzedQuery {
            context: SqlContext::InsideStringOrComment,
            prefix: String::new(),
            replace_range: clamped_cursor..clamped_cursor,
            scope: QueryScope::default(),
            statement_prefers_uppercase: None,
        };
    }

    let all_tokens = tokenize_sql(stmt_sql);
    let scope = extract_scope(&all_tokens);
    let statement_prefers_uppercase = detect_statement_keyword_case(&all_tokens);

    // Extract prefix immediately before `local_cursor`.
    let before_cursor = &stmt_sql[..local_cursor];
    let prefix_len = trailing_ident_bytes(before_cursor);
    let prefix_start_local = local_cursor - prefix_len;
    let prefix = stmt_sql[prefix_start_local..local_cursor].to_string();
    let replace_range = (stmt_start + prefix_start_local)..clamped_cursor;

    // Tokens strictly before the current prefix.
    let tokens_before: Vec<&SqlToken> = all_tokens
        .iter()
        .filter(|t| t.range.end <= prefix_start_local)
        .collect();

    // Check PostgreSQL `::` cast context first.
    if engine == EngineKind::PostgreSql
        && tokens_before
            .last()
            .is_some_and(|t| t.kind == TokenKind::DoubleColon)
    {
        return AnalyzedQuery {
            context: SqlContext::TypeCast,
            prefix,
            replace_range,
            scope,
            statement_prefers_uppercase,
        };
    }

    // Check qualified dot chain (`seeker.`, `rr.rev`, `db.tbl.col`).
    if let Some((chain, before_chain_tokens)) = extract_trailing_dot_chain(&tokens_before) {
        let in_table_position =
            !filter_mode && is_table_reference_position(before_chain_tokens);
        return AnalyzedQuery {
            context: SqlContext::QualifiedMember {
                chain,
                in_table_position,
            },
            prefix,
            replace_range,
            scope,
            statement_prefers_uppercase,
        };
    }

    let context = if filter_mode {
        SqlContext::WhereOrFilter
    } else {
        classify_clause_context(&tokens_before, &scope)
    };

    AnalyzedQuery {
        context,
        prefix,
        replace_range,
        scope,
        statement_prefers_uppercase,
    }
}

/// Extracts the dot-separated identifier chain right before the cursor (if tokens end with `.`).
/// Returns `(chain, tokens_before_the_chain)`.
fn extract_trailing_dot_chain<'a>(
    tokens_before: &'a [&'a SqlToken],
) -> Option<(Vec<String>, &'a [&'a SqlToken])> {
    if !tokens_before
        .last()
        .is_some_and(|t| t.kind == TokenKind::Dot)
    {
        return None;
    }

    let mut idx = tokens_before.len() - 1; // points at final `.`
    let mut chain_rev = Vec::new();

    while idx > 0 {
        let prev = tokens_before[idx - 1];
        if matches!(prev.kind, TokenKind::Word | TokenKind::QuotedIdent) {
            chain_rev.push(prev.unquoted_ident());
            idx -= 1;
            if idx > 0 && tokens_before[idx - 1].kind == TokenKind::Dot {
                idx -= 1;
                continue;
            }
        }
        break;
    }

    if chain_rev.is_empty() {
        return None;
    }
    chain_rev.reverse();
    Some((chain_rev, &tokens_before[..idx]))
}

/// Checks if the tokens immediately preceding a table/qualifier put us in a table-reference slot.
fn is_table_reference_position(tokens: &[&SqlToken]) -> bool {
    let Some(last) = tokens.last() else {
        return false;
    };
    if last.is_word_ci("FROM")
        || last.is_word_ci("JOIN")
        || last.is_word_ci("STRAIGHT_JOIN")
        || last.is_word_ci("INTO")
        || last.is_word_ci("UPDATE")
        || last.is_word_ci("TABLE")
        || last.is_word_ci("TRUNCATE")
        || last.is_word_ci("DESCRIBE")
        || last.is_word_ci("DESC")
    {
        return true;
    }
    // Comma inside a FROM clause (`SELECT * FROM a, <cursor>`)
    if last.kind == TokenKind::Comma {
        return nearest_clause_keyword(tokens).is_some_and(|kw| kw.eq_ignore_ascii_case("FROM"));
    }
    false
}

/// Classifies the expected SQL clause context from tokens before the cursor prefix.
fn classify_clause_context(tokens: &[&SqlToken], scope: &QueryScope) -> SqlContext {
    if tokens.is_empty() {
        return SqlContext::StatementStart;
    }

    let last = tokens[tokens.len() - 1];

    // Right after `(` after `INSERT INTO [schema.]table (`
    if let Some((schema, table)) = detect_insert_columns_context(tokens) {
        return SqlContext::InsertColumns { schema, table };
    }

    // Right after `(` (subquery start) or `UNION` / `UNION ALL`
    if last.kind == TokenKind::LParen {
        // Check if it's a subquery after `FROM (` or `IN (` or `EXISTS (` or `AS (`
        if tokens.len() >= 2 {
            let prev = tokens[tokens.len() - 2];
            if prev.is_word_ci("AS")
                || prev.is_word_ci("IN")
                || prev.is_word_ci("EXISTS")
                || prev.is_word_ci("FROM")
                || prev.is_word_ci("JOIN")
            {
                return SqlContext::StatementStart;
            }
        }
    }
    if last.is_word_ci("UNION")
        || last.is_word_ci("INTERSECT")
        || last.is_word_ci("EXCEPT")
        || (tokens.len() >= 2
            && tokens[tokens.len() - 2].is_word_ci("UNION")
            && last.is_word_ci("ALL"))
    {
        return SqlContext::StatementStart;
    }

    // Direct table-reference keywords
    if is_table_reference_position(tokens) {
        return SqlContext::TableReference;
    }

    // `JOIN ... ON <cursor>` (only when the statement actually contains a JOIN, not `INSERT ... ON DUPLICATE KEY / ON CONFLICT`)
    let has_join = tokens
        .iter()
        .any(|t| t.is_word_ci("JOIN") || t.is_word_ci("STRAIGHT_JOIN"));
    if last.is_word_ci("ON") && has_join {
        return SqlContext::JoinOn;
    }

    // Scan backwards at paren depth 0 to find the governing clause.
    let mut depth = 0i32;
    for i in (0..tokens.len()).rev() {
        let tok = tokens[i];
        match tok.kind {
            TokenKind::RParen => depth += 1,
            TokenKind::LParen => {
                if depth == 0 {
                    // Inside an unclosed paren: check what preceded `(`.
                    if i > 0 && tokens[i - 1].is_word_ci("AS") {
                        return SqlContext::StatementStart;
                    }
                    return SqlContext::WhereOrFilter;
                }
                depth -= 1;
            }
            TokenKind::Word if depth == 0 => {
                let upper = tok.text.to_ascii_uppercase();
                match upper.as_str() {
                    "SELECT" => {
                        return classify_inside_select(tokens, i);
                    }
                    "FROM" => {
                        // Already handled `FROM ` above; here we have `FROM users <cursor>`,
                        // where next clause (`WHERE`, `JOIN`, `ORDER BY`, `GROUP BY`, `LIMIT`) is expected.
                        return SqlContext::WhereOrFilter;
                    }
                    "ON" if has_join => {
                        // If we are still right after `ON` or `ON ... AND`
                        return SqlContext::JoinOn;
                    }
                    "WHERE" | "HAVING" => {
                        return SqlContext::WhereOrFilter;
                    }
                    "BY" => {
                        if i > 0
                            && (tokens[i - 1].is_word_ci("GROUP")
                                || tokens[i - 1].is_word_ci("ORDER")
                                || tokens[i - 1].is_word_ci("PARTITION"))
                        {
                            return SqlContext::GroupOrOrderBy;
                        }
                    }
                    "SET" => {
                        if let Some(first_table) = scope.tables.first() {
                            return SqlContext::UpdateSet {
                                schema: first_table.schema.clone(),
                                table: first_table.table.clone(),
                            };
                        }
                        return SqlContext::WhereOrFilter;
                    }
                    "JOIN" | "STRAIGHT_JOIN" => {
                        // After `JOIN tbl alias <cursor>`, `ON` / `USING` / `WHERE` is expected.
                        return SqlContext::WhereOrFilter;
                    }
                    "VALUES" => {
                        return SqlContext::WhereOrFilter;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    SqlContext::StatementStart
}

/// Distinguishes `SelectList` (`SELECT |`, `SELECT id, |`, `SELECT DISTINCT |`)
/// from `AfterSelectExpr` (`SELECT * |`, `SELECT id |`, `SELECT COUNT(*) |`).
fn classify_inside_select(tokens: &[&SqlToken], select_idx: usize) -> SqlContext {
    let after_select = &tokens[select_idx + 1..];
    let Some(last) = after_select.last() else {
        return SqlContext::SelectList;
    };

    if last.kind == TokenKind::Comma
        || last.kind == TokenKind::Operator
        || last.kind == TokenKind::LParen
        || last.is_word_ci("DISTINCT")
        || last.is_word_ci("ALL")
        || last.is_word_ci("AS")
        || last.is_word_ci("CASE")
        || last.is_word_ci("WHEN")
        || last.is_word_ci("THEN")
        || last.is_word_ci("ELSE")
    {
        return SqlContext::SelectList;
    }

    // After `*`, identifier, literal, or `)` in a SELECT list -> `FROM` is strongly expected next!
    SqlContext::AfterSelectExpr
}

/// Detects `INSERT INTO [schema.]table (col1, <cursor>)`.
fn detect_insert_columns_context(tokens: &[&SqlToken]) -> Option<(Option<String>, String)> {
    // Find the innermost unclosed `(`.
    let mut depth = 0i32;
    let mut open_paren_idx = None;
    for i in (0..tokens.len()).rev() {
        match tokens[i].kind {
            TokenKind::RParen => depth += 1,
            TokenKind::LParen => {
                if depth == 0 {
                    open_paren_idx = Some(i);
                    break;
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    let paren_idx = open_paren_idx?;
    if paren_idx < 2 {
        return None;
    }

    // Parse `[schema.]table` right before `(`.
    let table_tok = tokens[paren_idx - 1];
    if !matches!(table_tok.kind, TokenKind::Word | TokenKind::QuotedIdent) {
        return None;
    }
    let table = table_tok.unquoted_ident();
    let (schema, before_table_idx) = if paren_idx >= 3
        && tokens[paren_idx - 2].kind == TokenKind::Dot
        && matches!(
            tokens[paren_idx - 3].kind,
            TokenKind::Word | TokenKind::QuotedIdent
        ) {
        (Some(tokens[paren_idx - 3].unquoted_ident()), paren_idx - 3)
    } else {
        (None, paren_idx - 1)
    };

    if before_table_idx > 0 && tokens[before_table_idx - 1].is_word_ci("INTO") {
        return Some((schema, table));
    }
    None
}

fn nearest_clause_keyword<'a>(tokens: &'a [&'a SqlToken]) -> Option<&'a str> {
    let mut depth = 0i32;
    for tok in tokens.iter().rev() {
        match tok.kind {
            TokenKind::RParen => depth += 1,
            TokenKind::LParen => depth -= 1,
            TokenKind::Word if depth == 0 => {
                if matches!(
                    tok.text.to_ascii_uppercase().as_str(),
                    "SELECT" | "FROM" | "WHERE" | "GROUP" | "ORDER" | "HAVING" | "SET"
                ) {
                    return Some(&tok.text);
                }
            }
            _ => {}
        }
    }
    None
}

/// Extracts all table bindings, forward aliases, CTEs, and aliased subqueries from the statement.
pub fn extract_scope(tokens: &[SqlToken]) -> QueryScope {
    let mut scope = QueryScope::default();
    let len = tokens.len();

    // 1. Parse `WITH [RECURSIVE] cte_name [(cols)] AS ( ... )`
    if let Some(with_idx) = tokens.iter().position(|t| t.is_word_ci("WITH")) {
        let mut i = with_idx + 1;
        if i < len && tokens[i].is_word_ci("RECURSIVE") {
            i += 1;
        }
        while i < len {
            if !matches!(tokens[i].kind, TokenKind::Word | TokenKind::QuotedIdent) {
                break;
            }
            let cte_name = tokens[i].unquoted_ident();
            i += 1;

            // Optional explicit column list: `cte(col1, col2)`
            let mut explicit_cols: Vec<String> = Vec::new();
            if i < len && tokens[i].kind == TokenKind::LParen {
                if let Some(close) = find_matching_rparen(tokens, i) {
                    for tok in &tokens[i + 1..close] {
                        if matches!(tok.kind, TokenKind::Word | TokenKind::QuotedIdent) {
                            explicit_cols.push(tok.unquoted_ident());
                        }
                    }
                    i = close + 1;
                } else {
                    break;
                }
            }

            if i < len && tokens[i].is_word_ci("AS") {
                i += 1;
            } else {
                break;
            }
            // Optional PostgreSQL `[NOT] MATERIALIZED`
            if i < len && tokens[i].is_word_ci("NOT") {
                i += 1;
            }
            if i < len && tokens[i].is_word_ci("MATERIALIZED") {
                i += 1;
            }

            if i < len && tokens[i].kind == TokenKind::LParen {
                if let Some(close) = find_matching_rparen(tokens, i) {
                    let cols = if !explicit_cols.is_empty() {
                        explicit_cols
                    } else {
                        extract_select_projected_columns(&tokens[i + 1..close])
                    };
                    scope.ctes.push((cte_name, cols));
                    i = close + 1;
                } else {
                    // Unclosed CTE paren while typing: extract from remaining tokens.
                    let cols = if !explicit_cols.is_empty() {
                        explicit_cols
                    } else {
                        extract_select_projected_columns(&tokens[i + 1..])
                    };
                    scope.ctes.push((cte_name, cols));
                    break;
                }
            } else {
                break;
            }

            if i < len && tokens[i].kind == TokenKind::Comma {
                i += 1;
                continue;
            }
            break;
        }
    }

    // 2. Scan `FROM`, `JOIN`, `UPDATE`, `INTO` clauses across the entire statement
    //    (enables forward alias resolution like `SELECT rr. FROM seeker.resume_revision rr`).
    let mut i = 0usize;
    while i < len {
        let is_from = tokens[i].is_word_ci("FROM");
        let is_join = tokens[i].is_word_ci("JOIN") || tokens[i].is_word_ci("STRAIGHT_JOIN");
        let is_update = tokens[i].is_word_ci("UPDATE");
        let is_into = tokens[i].is_word_ci("INTO");

        if is_from || is_join || is_update || is_into {
            i += 1;
            // Skip optional `LATERAL` / `ONLY`
            if i < len && (tokens[i].is_word_ci("LATERAL") || tokens[i].is_word_ci("ONLY")) {
                i += 1;
            }

            loop {
                if i >= len {
                    break;
                }
                if tokens[i].kind == TokenKind::LParen {
                    // Subquery: `FROM (SELECT ...) [AS] alias`
                    let close = find_matching_rparen(tokens, i).unwrap_or(len);
                    let inner = &tokens[i + 1..close.min(len)];
                    let projected = extract_select_projected_columns(inner);
                    i = (close + 1).min(len);
                    let (alias, next_i) = parse_optional_alias(tokens, i);
                    i = next_i;
                    if let Some(alias_name) = alias {
                        scope.tables.push(TableBinding {
                            schema: None,
                            table: alias_name.clone(),
                            alias: Some(alias_name),
                            projected_columns: Some(projected),
                            is_join,
                        });
                    }
                } else if matches!(tokens[i].kind, TokenKind::Word | TokenKind::QuotedIdent) {
                    if is_clause_stopper(&tokens[i].text) {
                        break;
                    }
                    let first = tokens[i].unquoted_ident();
                    i += 1;
                    let (schema, table) = if i + 1 < len
                        && tokens[i].kind == TokenKind::Dot
                        && matches!(tokens[i + 1].kind, TokenKind::Word | TokenKind::QuotedIdent)
                    {
                        let tbl = tokens[i + 1].unquoted_ident();
                        i += 2;
                        (Some(first), tbl)
                    } else {
                        (None, first)
                    };

                    let (alias, next_i) = parse_optional_alias(tokens, i);
                    i = next_i;

                    let projected_columns = if schema.is_none() {
                        scope.cte_columns(&table).map(|cols| cols.to_vec())
                    } else {
                        None
                    };

                    scope.tables.push(TableBinding {
                        schema,
                        table,
                        alias,
                        projected_columns,
                        is_join,
                    });
                } else {
                    break;
                }

                // Comma-separated tables are valid in `FROM a, b`
                if is_from && i < len && tokens[i].kind == TokenKind::Comma {
                    i += 1;
                    continue;
                }
                break;
            }
        } else {
            i += 1;
        }
    }

    scope
}

fn parse_optional_alias(tokens: &[SqlToken], mut i: usize) -> (Option<String>, usize) {
    let len = tokens.len();
    if i >= len {
        return (None, i);
    }
    if tokens[i].is_word_ci("AS") {
        if i + 1 < len && matches!(tokens[i + 1].kind, TokenKind::Word | TokenKind::QuotedIdent) {
            return (Some(tokens[i + 1].unquoted_ident()), i + 2);
        }
        return (None, i + 1);
    }
    if matches!(tokens[i].kind, TokenKind::Word | TokenKind::QuotedIdent)
        && !is_clause_stopper(&tokens[i].text)
    {
        let alias = tokens[i].unquoted_ident();
        i += 1;
        return (Some(alias), i);
    }
    (None, i)
}

fn is_clause_stopper(word: &str) -> bool {
    matches!(
        word.to_ascii_uppercase().as_str(),
        "SELECT"
            | "FROM"
            | "WHERE"
            | "JOIN"
            | "INNER"
            | "LEFT"
            | "RIGHT"
            | "FULL"
            | "OUTER"
            | "CROSS"
            | "NATURAL"
            | "STRAIGHT_JOIN"
            | "ON"
            | "USING"
            | "GROUP"
            | "ORDER"
            | "HAVING"
            | "LIMIT"
            | "OFFSET"
            | "FETCH"
            | "UNION"
            | "INTERSECT"
            | "EXCEPT"
            | "SET"
            | "VALUES"
            | "RETURNING"
            | "INTO"
            | "FOR"
            | "LOCK"
            | "FORCE"
            | "USE"
            | "IGNORE"
            | "WINDOW"
            | "QUALIFY"
            | "WITH"
            | "WHEN"
            | "THEN"
            | "ELSE"
            | "END"
    )
}

/// Extracts projected column names/aliases from a `SELECT ... FROM` token slice (for CTEs & subqueries).
fn extract_select_projected_columns(tokens: &[SqlToken]) -> Vec<String> {
    let Some(select_idx) = tokens.iter().position(|t| t.is_word_ci("SELECT")) else {
        return Vec::new();
    };
    let mut i = select_idx + 1;
    if i < tokens.len() && tokens[i].is_word_ci("DISTINCT") {
        i += 1;
    }

    let mut depth = 0i32;
    let mut item_tokens: Vec<&SqlToken> = Vec::new();
    let mut cols = Vec::new();

    while i < tokens.len() {
        let tok = &tokens[i];
        match tok.kind {
            TokenKind::LParen => {
                depth += 1;
                item_tokens.push(tok);
            }
            TokenKind::RParen => {
                if depth == 0 {
                    break;
                }
                depth -= 1;
                item_tokens.push(tok);
            }
            TokenKind::Comma if depth == 0 => {
                if let Some(col) = extract_projection_item_name(&item_tokens) {
                    cols.push(col);
                }
                item_tokens.clear();
            }
            TokenKind::Word if depth == 0 && tok.is_word_ci("FROM") => {
                break;
            }
            _ => {
                item_tokens.push(tok);
            }
        }
        i += 1;
    }

    if let Some(col) = extract_projection_item_name(&item_tokens) {
        cols.push(col);
    }

    cols
}

fn extract_projection_item_name(item: &[&SqlToken]) -> Option<String> {
    if item.is_empty() {
        return None;
    }
    // Check for explicit `... AS alias` at paren depth 0.
    let mut depth = 0i32;
    for i in (0..item.len()).rev() {
        match item[i].kind {
            TokenKind::RParen => depth += 1,
            TokenKind::LParen => depth -= 1,
            TokenKind::Word if depth == 0 && item[i].is_word_ci("AS") => {
                if let Some(next) = item.get(i + 1)
                    && matches!(next.kind, TokenKind::Word | TokenKind::QuotedIdent)
                {
                    return Some(next.unquoted_ident());
                }
            }
            _ => {}
        }
    }
    // Otherwise take the trailing identifier (`u.email` -> `email`, `id` -> `id`, `expr alias` -> `alias`).
    let last = *item.last()?;
    if matches!(last.kind, TokenKind::Word | TokenKind::QuotedIdent) {
        return Some(last.unquoted_ident());
    }
    None
}

fn find_matching_rparen(tokens: &[SqlToken], open_idx: usize) -> Option<usize> {
    let mut depth = 0i32;
    for (idx, tok) in tokens.iter().enumerate().skip(open_idx) {
        match tok.kind {
            TokenKind::LParen => depth += 1,
            TokenKind::RParen => {
                depth -= 1;
                if depth == 0 {
                    return Some(idx);
                }
            }
            _ => {}
        }
    }
    None
}

/// Tokenizes a SQL statement into fault-tolerant tokens, skipping whitespace and comments.
pub fn tokenize_sql(sql: &str) -> Vec<SqlToken> {
    let bytes = sql.as_bytes();
    let len = bytes.len();
    let mut tokens = Vec::new();
    let mut i = 0usize;

    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Line comment `--` or `#`
        if (b == b'-' && i + 1 < len && bytes[i + 1] == b'-') || b == b'#' {
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Block comment `/* ... */`
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
            continue;
        }
        // Single-quoted string literal
        if b == b'\'' {
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                } else if bytes[i] == b'\'' {
                    i += 1;
                    if i < len && bytes[i] == b'\'' {
                        i += 1;
                    } else {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            tokens.push(SqlToken {
                kind: TokenKind::StringLiteral,
                text: sql[start..i].to_string(),
                range: start..i,
            });
            continue;
        }
        // Quoted identifier (`...` or "...")
        if b == b'`' || b == b'"' {
            let quote = b;
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == quote {
                    i += 1;
                    if i < len && bytes[i] == quote {
                        i += 1;
                    } else {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            tokens.push(SqlToken {
                kind: TokenKind::QuotedIdent,
                text: sql[start..i].to_string(),
                range: start..i,
            });
            continue;
        }
        // Double colon `::`
        if b == b':' && i + 1 < len && bytes[i + 1] == b':' {
            tokens.push(SqlToken {
                kind: TokenKind::DoubleColon,
                text: "::".to_string(),
                range: i..i + 2,
            });
            i += 2;
            continue;
        }
        // Punctuation
        match b {
            b'.' => {
                tokens.push(SqlToken {
                    kind: TokenKind::Dot,
                    text: ".".to_string(),
                    range: i..i + 1,
                });
                i += 1;
                continue;
            }
            b',' => {
                tokens.push(SqlToken {
                    kind: TokenKind::Comma,
                    text: ",".to_string(),
                    range: i..i + 1,
                });
                i += 1;
                continue;
            }
            b'(' => {
                tokens.push(SqlToken {
                    kind: TokenKind::LParen,
                    text: "(".to_string(),
                    range: i..i + 1,
                });
                i += 1;
                continue;
            }
            b')' => {
                tokens.push(SqlToken {
                    kind: TokenKind::RParen,
                    text: ")".to_string(),
                    range: i..i + 1,
                });
                i += 1;
                continue;
            }
            b'*' => {
                tokens.push(SqlToken {
                    kind: TokenKind::Star,
                    text: "*".to_string(),
                    range: i..i + 1,
                });
                i += 1;
                continue;
            }
            b';' => {
                tokens.push(SqlToken {
                    kind: TokenKind::Semicolon,
                    text: ";".to_string(),
                    range: i..i + 1,
                });
                i += 1;
                continue;
            }
            _ => {}
        }
        // Number
        if b.is_ascii_digit() {
            let start = i;
            while i < len && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                i += 1;
            }
            tokens.push(SqlToken {
                kind: TokenKind::Number,
                text: sql[start..i].to_string(),
                range: start..i,
            });
            continue;
        }
        // Identifier / keyword
        if b.is_ascii_alphabetic() || b == b'_' || b == b'$' || b >= 0x80 {
            let start = i;
            while i < len {
                let c = bytes[i];
                if c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c >= 0x80 {
                    i += 1;
                } else {
                    break;
                }
            }
            tokens.push(SqlToken {
                kind: TokenKind::Word,
                text: sql[start..i].to_string(),
                range: start..i,
            });
            continue;
        }
        // Operator (`=`, `<`, `>`, `!`, `+`, `-`, `/`, `|`, etc.)
        let start = i;
        i += 1;
        while i < len && matches!(bytes[i], b'=' | b'<' | b'>' | b'!' | b'|' | b'&' | b':') {
            i += 1;
        }
        tokens.push(SqlToken {
            kind: TokenKind::Operator,
            text: sql[start..i].to_string(),
            range: start..i,
        });
    }

    tokens
}

fn detect_statement_keyword_case(tokens: &[SqlToken]) -> Option<bool> {
    let mut upper = 0usize;
    let mut lower = 0usize;
    for tok in tokens {
        if tok.kind != TokenKind::Word {
            continue;
        }
        if matches!(
            tok.text.to_ascii_uppercase().as_str(),
            "SELECT" | "FROM" | "WHERE" | "JOIN" | "INSERT" | "UPDATE" | "DELETE" | "WITH"
        ) {
            if tok.text.chars().all(|c| !c.is_alphabetic() || c.is_uppercase()) {
                upper += 1;
            } else if tok.text.chars().all(|c| !c.is_alphabetic() || c.is_lowercase()) {
                lower += 1;
            }
        }
    }
    if upper == 0 && lower == 0 {
        None
    } else {
        Some(upper >= lower)
    }
}

fn trailing_ident_bytes(before_cursor: &str) -> usize {
    before_cursor
        .chars()
        .rev()
        .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '$')
        .map(char::len_utf8)
        .sum()
}

fn find_current_statement_start(full_sql: &str, cursor_byte: usize) -> usize {
    full_sql[..cursor_byte]
        .rfind(';')
        .map(|pos| pos + 1)
        .unwrap_or(0)
}

fn clamp_to_char_boundary(s: &str, byte: usize) -> usize {
    let mut b = byte.min(s.len());
    while b > 0 && !s.is_char_boundary(b) {
        b -= 1;
    }
    b
}

/// Checks if `cursor` lies inside an unclosed single-quoted string literal or SQL comment.
fn is_inside_string_or_comment(sql: &str, cursor: usize) -> bool {
    let bytes = sql.as_bytes();
    let limit = cursor.min(bytes.len());
    let mut state = ScanState::Normal;
    let mut j = 0usize;
    while j < limit {
        let b = bytes[j];
        match state {
            ScanState::Normal => {
                if b == b'\'' {
                    state = ScanState::SingleQuote;
                    j += 1;
                } else if (b == b'-' && j + 1 < limit && bytes[j + 1] == b'-') || b == b'#' {
                    state = ScanState::LineComment;
                    j += if b == b'#' { 1 } else { 2 };
                } else if b == b'/' && j + 1 < limit && bytes[j + 1] == b'*' {
                    state = ScanState::BlockComment;
                    j += 2;
                } else {
                    j += 1;
                }
            }
            ScanState::SingleQuote => {
                if b == b'\\' && j + 1 < limit {
                    j += 2;
                } else if b == b'\'' {
                    if j + 1 < limit && bytes[j + 1] == b'\'' {
                        j += 2;
                    } else {
                        state = ScanState::Normal;
                        j += 1;
                    }
                } else {
                    j += 1;
                }
            }
            ScanState::LineComment => {
                if b == b'\n' {
                    state = ScanState::Normal;
                }
                j += 1;
            }
            ScanState::BlockComment => {
                if b == b'*' && j + 1 < limit && bytes[j + 1] == b'/' {
                    state = ScanState::Normal;
                    j += 2;
                } else {
                    j += 1;
                }
            }
        }
    }

    !matches!(state, ScanState::Normal)
}

#[derive(Clone, Copy)]
enum ScanState {
    Normal,
    SingleQuote,
    LineComment,
    BlockComment,
}
