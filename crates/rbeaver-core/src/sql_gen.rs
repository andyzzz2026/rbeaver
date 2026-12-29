//! DBeaver-style SQL statement generator for selected Data Grid rows.
//!
//! Supports:
//! - `SELECT .. WHERE .. =`
//! - `SELECT .. WHERE .. IN`
//! - `INSERT`
//! - `UPDATE`
//! - `DELETE by Unique Key`
//! - `CREATE` (metadata fallback when live server DDL is unavailable)

use std::collections::HashSet;

use crate::config::EngineKind;
use crate::edit_buffer::EditBuffer;
use crate::result::{CellValue, ColumnMeta, ResultBatch};

/// SQL statement generation modes offered in the Data Grid right-click `Generate SQL` submenu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GenerateSqlKind {
    SelectWhereEquals,
    SelectWhereIn,
    Insert,
    Update,
    DeleteByUniqueKey,
    Create,
}

impl GenerateSqlKind {
    pub const ALL: [Self; 6] = [
        Self::SelectWhereEquals,
        Self::SelectWhereIn,
        Self::Insert,
        Self::Update,
        Self::DeleteByUniqueKey,
        Self::Create,
    ];

    pub const fn menu_label(self) -> &'static str {
        match self {
            Self::SelectWhereEquals => "SELECT .. WHERE .. =",
            Self::SelectWhereIn => "SELECT .. WHERE .. IN",
            Self::Insert => "INSERT",
            Self::Update => "UPDATE",
            Self::DeleteByUniqueKey => "DELETE by Unique Key",
            Self::Create => "CREATE",
        }
    }

    pub const fn dialog_title(self) -> &'static str {
        match self {
            Self::SelectWhereEquals => "Generated SQL — SELECT .. WHERE .. =",
            Self::SelectWhereIn => "Generated SQL — SELECT .. WHERE .. IN",
            Self::Insert => "Generated SQL — INSERT",
            Self::Update => "Generated SQL — UPDATE",
            Self::DeleteByUniqueKey => "Generated SQL — DELETE by Unique Key",
            Self::Create => "Generated SQL — CREATE TABLE",
        }
    }
}

/// Target table and dialect context for SQL generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SqlGenTarget<'a> {
    pub engine: EngineKind,
    pub schema: Option<&'a str>,
    pub table: &'a str,
}

impl<'a> SqlGenTarget<'a> {
    pub fn qualified_name(&self) -> String {
        let table = if self.table.trim().is_empty() {
            "exported_table"
        } else {
            self.table.trim()
        };
        match self.schema.map(str::trim).filter(|s| !s.is_empty()) {
            Some(schema) => format!(
                "{}.{}",
                quote_sql_ident_smart(self.engine, schema),
                quote_sql_ident_smart(self.engine, table)
            ),
            None => quote_sql_ident_smart(self.engine, table),
        }
    }
}

/// Quotes an SQL identifier only when necessary (empty, starts with a digit,
/// contains non-`[A-Za-z0-9_]` characters, matches a SQL reserved keyword or
/// built-in function name like `to_date`, or contains uppercase ASCII letters
/// under PostgreSQL).
///
/// Matches DBeaver's clean output style, e.g.:
/// - `booking.booking_reference` (unquoted)
/// - `` `to_date` `` (MySQL/MariaDB) / `"to_date"` (PostgreSQL)
pub fn quote_sql_ident_smart(engine: EngineKind, ident: &str) -> String {
    let needs_quotes = ident.is_empty()
        || ident.as_bytes()[0].is_ascii_digit()
        || !ident
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        || is_reserved_or_builtin(ident)
        || (matches!(engine, EngineKind::PostgreSql)
            && ident.bytes().any(|b| b.is_ascii_uppercase()));

    if needs_quotes {
        engine.quote_ident(ident)
    } else {
        ident.to_string()
    }
}

fn is_reserved_or_builtin(ident: &str) -> bool {
    matches!(
        ident.to_ascii_lowercase().as_str(),
        "to_date"
            | "date"
            | "time"
            | "timestamp"
            | "order"
            | "group"
            | "select"
            | "from"
            | "where"
            | "key"
            | "index"
            | "values"
            | "table"
            | "column"
            | "user"
            | "status"
            | "type"
            | "default"
            | "check"
            | "limit"
            | "offset"
            | "desc"
            | "asc"
            | "primary"
            | "foreign"
            | "references"
            | "constraint"
            | "in"
            | "is"
            | "null"
            | "true"
            | "false"
            | "and"
            | "or"
            | "not"
            | "as"
            | "by"
            | "on"
            | "join"
            | "left"
            | "right"
            | "inner"
            | "outer"
            | "union"
            | "distinct"
            | "all"
            | "case"
            | "when"
            | "then"
            | "else"
            | "end"
            | "create"
            | "alter"
            | "drop"
            | "insert"
            | "update"
            | "delete"
            | "set"
            | "into"
            | "to"
            | "rank"
            | "row"
            | "rows"
            | "value"
            | "level"
            | "mode"
            | "option"
            | "show"
            | "use"
            | "database"
            | "schema"
            | "trigger"
            | "view"
            | "procedure"
            | "function"
            | "grant"
            | "revoke"
            | "begin"
            | "commit"
            | "rollback"
            | "transaction"
            | "lock"
            | "unlock"
            | "explain"
            | "analyze"
            | "exists"
            | "between"
            | "like"
            | "ilike"
            | "having"
            | "window"
            | "over"
            | "partition"
            | "current_date"
            | "current_time"
            | "current_timestamp"
            | "localtime"
            | "localtimestamp"
            | "to_char"
            | "to_number"
            | "to_timestamp"
            | "interval"
            | "year"
            | "month"
            | "day"
            | "hour"
            | "minute"
            | "second"
    )
}

fn read_cell(
    batch: &ResultBatch,
    edit_buffer: Option<&EditBuffer>,
    row: usize,
    col: usize,
) -> CellValue {
    match edit_buffer {
        Some(buf) => buf
            .effective_cell(batch, row, col)
            .unwrap_or(CellValue::Null),
        None => batch.get_cell(row, col).unwrap_or(CellValue::Null),
    }
}

fn predicate_eq(col_sql: &str, cell: &CellValue, engine: EngineKind) -> String {
    if cell.is_null() {
        format!("{col_sql} IS NULL")
    } else {
        format!("{col_sql}={}", cell.to_sql_literal(engine))
    }
}

/// Generates DBeaver-style SQL statements for the specified rows.
pub fn generate_sql_for_rows(
    batch: &ResultBatch,
    edit_buffer: Option<&EditBuffer>,
    row_indices: &[usize],
    active_col: Option<usize>,
    target: &SqlGenTarget<'_>,
    kind: GenerateSqlKind,
) -> String {
    if kind == GenerateSqlKind::Create {
        return generate_fallback_create_table_sql(&batch.columns, target);
    }

    if batch.columns.is_empty() || row_indices.is_empty() {
        return String::new();
    }

    let engine = target.engine;
    let qualified_table = target.qualified_name();
    let col_idents: Vec<String> = batch
        .columns
        .iter()
        .map(|c| quote_sql_ident_smart(engine, c.effective_column_name()))
        .collect();
    let cols_joined = col_idents.join(", ");

    let pk_indices: Vec<usize> = batch
        .columns
        .iter()
        .enumerate()
        .filter(|(_, c)| c.is_primary_key)
        .map(|(i, _)| i)
        .collect();
    let all_indices: Vec<usize> = (0..batch.columns.len()).collect();
    let where_indices: &[usize] = if pk_indices.is_empty() {
        &all_indices
    } else {
        &pk_indices
    };

    match kind {
        GenerateSqlKind::Insert => {
            let mut stmts = Vec::with_capacity(row_indices.len());
            for &row_idx in row_indices {
                let vals: Vec<String> = (0..batch.columns.len())
                    .map(|col_idx| read_cell(batch, edit_buffer, row_idx, col_idx).to_sql_literal(engine))
                    .collect();
                stmts.push(format!(
                    "INSERT INTO {qualified_table}\n({cols_joined})\nVALUES({});",
                    vals.join(", ")
                ));
            }
            stmts.join("\n")
        }
        GenerateSqlKind::SelectWhereEquals => {
            let mut stmts = Vec::with_capacity(row_indices.len());
            for &row_idx in row_indices {
                let preds: Vec<String> = where_indices
                    .iter()
                    .map(|&col_idx| {
                        let cell = read_cell(batch, edit_buffer, row_idx, col_idx);
                        predicate_eq(&col_idents[col_idx], &cell, engine)
                    })
                    .collect();
                stmts.push(format!(
                    "SELECT {cols_joined}\nFROM {qualified_table}\nWHERE {};",
                    preds.join(" AND ")
                ));
            }
            stmts.join("\n")
        }
        GenerateSqlKind::SelectWhereIn => {
            if pk_indices.len() > 1 {
                let pk_cols = pk_indices
                    .iter()
                    .map(|&i| col_idents[i].as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                let mut seen = HashSet::new();
                let mut tuples = Vec::new();
                for &row_idx in row_indices {
                    let tuple = format!(
                        "({})",
                        pk_indices
                            .iter()
                            .map(|&col_idx| {
                                read_cell(batch, edit_buffer, row_idx, col_idx)
                                    .to_sql_literal(engine)
                            })
                            .collect::<Vec<_>>()
                            .join(", ")
                    );
                    if seen.insert(tuple.clone()) {
                        tuples.push(tuple);
                    }
                }
                format!(
                    "SELECT {cols_joined}\nFROM {qualified_table}\nWHERE ({pk_cols}) IN ({});",
                    tuples.join(", ")
                )
            } else {
                let target_col = if pk_indices.len() == 1 {
                    pk_indices[0]
                } else {
                    active_col
                        .filter(|&c| c < batch.columns.len())
                        .unwrap_or(0)
                };
                let target_col_sql = &col_idents[target_col];
                let mut seen = HashSet::new();
                let mut literals = Vec::new();
                let mut has_null = false;

                for &row_idx in row_indices {
                    let cell = read_cell(batch, edit_buffer, row_idx, target_col);
                    if cell.is_null() {
                        has_null = true;
                    } else {
                        let lit = cell.to_sql_literal(engine);
                        if seen.insert(lit.clone()) {
                            literals.push(lit);
                        }
                    }
                }

                let where_expr = match (literals.is_empty(), has_null) {
                    (false, false) => format!("{target_col_sql} IN ({})", literals.join(", ")),
                    (false, true) => format!(
                        "{target_col_sql} IN ({}) OR {target_col_sql} IS NULL",
                        literals.join(", ")
                    ),
                    (true, true) => format!("{target_col_sql} IS NULL"),
                    (true, false) => "1 = 0".to_string(),
                };

                format!("SELECT {cols_joined}\nFROM {qualified_table}\nWHERE {where_expr};")
            }
        }
        GenerateSqlKind::Update => {
            let non_pk_indices: Vec<usize> = (0..batch.columns.len())
                .filter(|i| !pk_indices.contains(i))
                .collect();
            let set_indices: &[usize] = if pk_indices.is_empty() || non_pk_indices.is_empty() {
                &all_indices
            } else {
                &non_pk_indices
            };

            let mut stmts = Vec::with_capacity(row_indices.len());
            for &row_idx in row_indices {
                let sets: Vec<String> = set_indices
                    .iter()
                    .map(|&col_idx| {
                        let lit = read_cell(batch, edit_buffer, row_idx, col_idx)
                            .to_sql_literal(engine);
                        format!("{}={lit}", col_idents[col_idx])
                    })
                    .collect();
                let preds: Vec<String> = where_indices
                    .iter()
                    .map(|&col_idx| {
                        let cell = read_cell(batch, edit_buffer, row_idx, col_idx);
                        predicate_eq(&col_idents[col_idx], &cell, engine)
                    })
                    .collect();
                stmts.push(format!(
                    "UPDATE {qualified_table}\nSET {}\nWHERE {};",
                    sets.join(", "),
                    preds.join(" AND ")
                ));
            }
            stmts.join("\n")
        }
        GenerateSqlKind::DeleteByUniqueKey => {
            let mut out = String::new();
            if pk_indices.is_empty() {
                out.push_str(
                    "-- Note: No primary key metadata found; matching all columns\n",
                );
            }
            let mut stmts = Vec::with_capacity(row_indices.len());
            for &row_idx in row_indices {
                let preds: Vec<String> = where_indices
                    .iter()
                    .map(|&col_idx| {
                        let cell = read_cell(batch, edit_buffer, row_idx, col_idx);
                        predicate_eq(&col_idents[col_idx], &cell, engine)
                    })
                    .collect();
                stmts.push(format!(
                    "DELETE FROM {qualified_table}\nWHERE {};",
                    preds.join(" AND ")
                ));
            }
            out.push_str(&stmts.join("\n"));
            out
        }
        GenerateSqlKind::Create => unreachable!(),
    }
}

/// Generates a best-effort `CREATE TABLE` DDL statement from result column metadata
/// when live server DDL (`session.table_ddl`) is unavailable.
pub fn generate_fallback_create_table_sql(
    columns: &[ColumnMeta],
    target: &SqlGenTarget<'_>,
) -> String {
    let qualified_table = target.qualified_name();
    if columns.is_empty() {
        return format!("CREATE TABLE {qualified_table} (\n);");
    }

    let mut lines = Vec::with_capacity(columns.len() + 1);
    let mut pk_cols = Vec::new();

    for col in columns {
        let name_sql = quote_sql_ident_smart(target.engine, col.effective_column_name());
        let raw_type = col.raw_type_name.trim();
        let sql_type = if raw_type.is_empty() {
            "TEXT"
        } else {
            raw_type
        };
        let null_suffix = if !col.nullable { " NOT NULL" } else { "" };
        lines.push(format!("  {name_sql} {sql_type}{null_suffix}"));
        if col.is_primary_key {
            pk_cols.push(name_sql);
        }
    }

    if !pk_cols.is_empty() {
        lines.push(format!("  PRIMARY KEY ({})", pk_cols.join(", ")));
    }

    format!("CREATE TABLE {qualified_table} (\n{}\n);", lines.join(",\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::result::ColumnType;

    fn sample_booking_batch() -> ResultBatch {
        let mut id = ColumnMeta::simple("id", ColumnType::Integer, "INT");
        id.is_primary_key = true;
        id.nullable = false;
        let code = ColumnMeta::simple("code", ColumnType::Text, "VARCHAR(64)");
        let channel_code = ColumnMeta::simple("channel_code", ColumnType::Text, "VARCHAR(32)");
        let booking_id = ColumnMeta::simple("booking_id", ColumnType::Integer, "INT");
        let service_code = ColumnMeta::simple("service_code", ColumnType::Text, "VARCHAR(32)");
        let from_date = ColumnMeta::simple("from_date", ColumnType::Date, "DATE");
        let to_date = ColumnMeta::simple("to_date", ColumnType::Date, "DATE");

        let mut batch = ResultBatch::new(
            vec![
                id,
                code,
                channel_code,
                booking_id,
                service_code,
                from_date,
                to_date,
            ],
            3,
        );
        batch
            .push_row(vec![
                CellValue::Int(7),
                CellValue::Text("ref-B20b146597".into()),
                CellValue::Text("vl24h".into()),
                CellValue::Int(185),
                CellValue::Null,
                CellValue::Text("2020-05-20".into()),
                CellValue::Text("2020-06-16".into()),
            ])
            .unwrap();
        batch
            .push_row(vec![
                CellValue::Int(8),
                CellValue::Text("ref-B20b249679".into()),
                CellValue::Text("vl24h".into()),
                CellValue::Int(185),
                CellValue::Null,
                CellValue::Text("2020-05-20".into()),
                CellValue::Text("2020-06-16".into()),
            ])
            .unwrap();
        batch
            .push_row(vec![
                CellValue::Int(25),
                CellValue::Text("ref-O'Brien".into()),
                CellValue::Text("tvn".into()),
                CellValue::Int(192),
                CellValue::Null,
                CellValue::Text("2020-05-22".into()),
                CellValue::Text("2020-08-30".into()),
            ])
            .unwrap();
        batch
    }

    #[test]
    fn smart_quoting_matches_dialect_and_keywords() {
        assert_eq!(
            quote_sql_ident_smart(EngineKind::MySql, "booking_reference"),
            "booking_reference"
        );
        assert_eq!(quote_sql_ident_smart(EngineKind::MySql, "to_date"), "`to_date`");
        assert_eq!(
            quote_sql_ident_smart(EngineKind::PostgreSql, "to_date"),
            "\"to_date\""
        );
        assert_eq!(
            quote_sql_ident_smart(EngineKind::PostgreSql, "UserId"),
            "\"UserId\""
        );
        assert_eq!(
            quote_sql_ident_smart(EngineKind::MySql, "my col"),
            "`my col`"
        );
        assert_eq!(quote_sql_ident_smart(EngineKind::MySql, "1abc"), "`1abc`");
    }

    #[test]
    fn generates_insert_matching_main_md_format() {
        let batch = sample_booking_batch();
        let target = SqlGenTarget {
            engine: EngineKind::MySql,
            schema: Some("booking"),
            table: "booking_reference",
        };
        let sql = generate_sql_for_rows(&batch, None, &[0, 1], None, &target, GenerateSqlKind::Insert);
        let expected = "\
INSERT INTO booking.booking_reference
(id, code, channel_code, booking_id, service_code, from_date, `to_date`)
VALUES(7, 'ref-B20b146597', 'vl24h', 185, NULL, '2020-05-20', '2020-06-16');
INSERT INTO booking.booking_reference
(id, code, channel_code, booking_id, service_code, from_date, `to_date`)
VALUES(8, 'ref-B20b249679', 'vl24h', 185, NULL, '2020-05-20', '2020-06-16');";
        assert_eq!(sql, expected);
    }

    #[test]
    fn escapes_single_quotes_in_insert_and_update() {
        let batch = sample_booking_batch();
        let target = SqlGenTarget {
            engine: EngineKind::PostgreSql,
            schema: Some("booking"),
            table: "booking_reference",
        };
        let insert =
            generate_sql_for_rows(&batch, None, &[2], None, &target, GenerateSqlKind::Insert);
        assert!(insert.contains("'ref-O''Brien'"));
        assert!(insert.contains("\"to_date\""));

        let update =
            generate_sql_for_rows(&batch, None, &[2], None, &target, GenerateSqlKind::Update);
        assert_eq!(
            update,
            "UPDATE booking.booking_reference\n\
SET code='ref-O''Brien', channel_code='tvn', booking_id=192, service_code=NULL, from_date='2020-05-22', \"to_date\"='2020-08-30'\n\
WHERE id=25;"
        );
    }

    #[test]
    fn generates_select_where_equals_and_in() {
        let batch = sample_booking_batch();
        let target = SqlGenTarget {
            engine: EngineKind::MySql,
            schema: Some("booking"),
            table: "booking_reference",
        };
        let sel_eq = generate_sql_for_rows(
            &batch,
            None,
            &[0, 2],
            None,
            &target,
            GenerateSqlKind::SelectWhereEquals,
        );
        assert!(sel_eq.contains("WHERE id=7;"));
        assert!(sel_eq.contains("WHERE id=25;"));

        let sel_in = generate_sql_for_rows(
            &batch,
            None,
            &[0, 1, 2],
            None,
            &target,
            GenerateSqlKind::SelectWhereIn,
        );
        assert_eq!(
            sel_in,
            "SELECT id, code, channel_code, booking_id, service_code, from_date, `to_date`\n\
FROM booking.booking_reference\n\
WHERE id IN (7, 8, 25);"
        );
    }

    #[test]
    fn generates_delete_with_and_without_primary_key() {
        let batch = sample_booking_batch();
        let target = SqlGenTarget {
            engine: EngineKind::MySql,
            schema: Some("booking"),
            table: "booking_reference",
        };
        let del_pk = generate_sql_for_rows(
            &batch,
            None,
            &[0],
            None,
            &target,
            GenerateSqlKind::DeleteByUniqueKey,
        );
        assert_eq!(del_pk, "DELETE FROM booking.booking_reference\nWHERE id=7;");

        // No PK fallback
        let cols = vec![
            ColumnMeta::simple("a", ColumnType::Integer, "INT"),
            ColumnMeta::simple("b", ColumnType::Text, "TEXT"),
        ];
        let mut no_pk = ResultBatch::new(cols, 1);
        no_pk
            .push_row(vec![CellValue::Int(1), CellValue::Null])
            .unwrap();
        let del_no_pk = generate_sql_for_rows(
            &no_pk,
            None,
            &[0],
            None,
            &target,
            GenerateSqlKind::DeleteByUniqueKey,
        );
        assert!(del_no_pk.starts_with("-- Note: No primary key metadata found"));
        assert!(del_no_pk.contains("WHERE a=1 AND b IS NULL;"));
    }

    #[test]
    fn generates_fallback_create_table() {
        let batch = sample_booking_batch();
        let target = SqlGenTarget {
            engine: EngineKind::MySql,
            schema: Some("booking"),
            table: "booking_reference",
        };
        let ddl = generate_sql_for_rows(&batch, None, &[0], None, &target, GenerateSqlKind::Create);
        assert!(ddl.starts_with("CREATE TABLE booking.booking_reference ("));
        assert!(ddl.contains("id INT NOT NULL"));
        assert!(ddl.contains("`to_date` DATE"));
        assert!(ddl.contains("PRIMARY KEY (id)"));
    }
}
