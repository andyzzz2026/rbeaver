//! Pure-Rust production safety analyzer for detecting dangerous SQL statements
//! (`DELETE` / `UPDATE` without `WHERE`, `DROP`, `TRUNCATE`).

use crate::config::EnvironmentTag;

/// Category of destructive / dangerous SQL operation requiring confirmation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DangerKind {
    DeleteWithoutWhere,
    UpdateWithoutWhere,
    DropStatement { object_kind: Option<String> },
    TruncateStatement,
}

impl DangerKind {
    pub fn short_label(&self) -> String {
        match self {
            Self::DeleteWithoutWhere => "DELETE without WHERE".to_string(),
            Self::UpdateWithoutWhere => "UPDATE without WHERE".to_string(),
            Self::DropStatement {
                object_kind: Some(kind),
            } => format!("DROP {kind}"),
            Self::DropStatement { object_kind: None } => "DROP statement".to_string(),
            Self::TruncateStatement => "TRUNCATE".to_string(),
        }
    }
}

/// A flagged dangerous statement along with a human-readable warning and preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DangerousStatement {
    pub kind: DangerKind,
    pub reason: String,
    pub sql_preview: String,
}

/// Detects whether a single SQL statement is potentially destructive.
///
/// Respects single/double/backtick/dollar-quoted strings, `--` / `#` / `/* ... */`
/// comments, parenthesis nesting (so a `WHERE` inside a subquery does NOT count as a
/// top-level `WHERE`), and leading CTEs (`WITH [RECURSIVE] ... DELETE/UPDATE ...`).
pub fn detect_dangerous_statement(sql: &str) -> Option<DangerousStatement> {
    let tokens = tokenize_top_level_keywords(sql);
    let first = tokens.first()?;

    let (main_kw, rest) = if first == "WITH" {
        // Find the main statement keyword after the CTE definitions at depth 0.
        let main_idx = tokens.iter().skip(1).position(|kw| {
            matches!(
                kw.as_str(),
                "DELETE" | "UPDATE" | "INSERT" | "SELECT" | "MERGE" | "VALUES" | "TABLE"
            )
        })?;
        let idx = main_idx + 1;
        (tokens[idx].as_str(), &tokens[idx + 1..])
    } else {
        (first.as_str(), &tokens[1..])
    };

    match main_kw {
        "DROP" => {
            let object_kind = rest.first().cloned().filter(|k| {
                matches!(
                    k.as_str(),
                    "TABLE"
                        | "DATABASE"
                        | "SCHEMA"
                        | "VIEW"
                        | "INDEX"
                        | "TRIGGER"
                        | "FUNCTION"
                        | "PROCEDURE"
                        | "EVENT"
                        | "SEQUENCE"
                        | "TYPE"
                        | "ROLE"
                        | "USER"
                        | "MATERIALIZED"
                )
            });
            let label = match &object_kind {
                Some(k) => format!("DROP {k}"),
                None => "DROP".to_string(),
            };
            Some(DangerousStatement {
                kind: DangerKind::DropStatement { object_kind },
                reason: format!("{label} permanently removes database objects and data."),
                sql_preview: make_preview(sql),
            })
        }
        "TRUNCATE" => Some(DangerousStatement {
            kind: DangerKind::TruncateStatement,
            reason: "TRUNCATE permanently removes all rows from the target table.".to_string(),
            sql_preview: make_preview(sql),
        }),
        "DELETE" => {
            if !rest.iter().any(|k| k == "WHERE") {
                Some(DangerousStatement {
                    kind: DangerKind::DeleteWithoutWhere,
                    reason: "DELETE statement has no top-level WHERE clause and will remove all rows."
                        .to_string(),
                    sql_preview: make_preview(sql),
                })
            } else {
                None
            }
        }
        "UPDATE" => {
            if !rest.iter().any(|k| k == "WHERE") {
                Some(DangerousStatement {
                    kind: DangerKind::UpdateWithoutWhere,
                    reason: "UPDATE statement has no top-level WHERE clause and will modify all rows."
                        .to_string(),
                    sql_preview: make_preview(sql),
                })
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Returns a warning if `sql` is dangerous AND the target connection is non-Local.
pub fn requires_safety_confirmation(
    sql: &str,
    env_tag: EnvironmentTag,
) -> Option<DangerousStatement> {
    if matches!(env_tag, EnvironmentTag::Local) {
        return None;
    }
    detect_dangerous_statement(sql)
}

/// Returns all dangerous statements in a batch for a non-Local connection.
pub fn detect_dangerous_statements(
    statements: &[&str],
    env_tag: EnvironmentTag,
) -> Vec<DangerousStatement> {
    if matches!(env_tag, EnvironmentTag::Local) {
        return Vec::new();
    }
    statements
        .iter()
        .filter_map(|sql| detect_dangerous_statement(sql))
        .collect()
}

fn make_preview(sql: &str) -> String {
    let collapsed = sql.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() > 140 {
        let prefix: String = collapsed.chars().take(139).collect();
        format!("{prefix}…")
    } else {
        collapsed
    }
}

/// Scans `sql` and returns uppercase ASCII keywords that appear at parenthesis depth 0,
/// skipping strings and comments cleanly.
fn tokenize_top_level_keywords(sql: &str) -> Vec<String> {
    let bytes = sql.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut paren_depth = 0usize;
    let mut keywords = Vec::new();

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
                keywords.push(sql[start..end].to_ascii_uppercase());
                i = end;
            }
            _ => i += 1,
        }
    }

    keywords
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

fn skip_ws_and_comments(bytes: &[u8], mut i: usize) -> usize {
    let len = bytes.len();
    while i < len {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
        } else if bytes[i] == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
        } else if bytes[i] == b'#' {
            i += 1;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
        } else if bytes[i] == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            let mut depth = 1usize;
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
        } else {
            break;
        }
    }
    i
}
