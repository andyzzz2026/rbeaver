use serde::{Deserialize, Serialize};

use crate::config::EngineKind;
use crate::error::{CoreError, CoreResult};
use crate::metadata::{ColumnDefinition, IndexInfo};
use crate::result::CellValue;

/// Schema modification operation produced by the Table Detail Designer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SchemaDiffOp {
    AddColumn {
        column: ColumnDefinition,
        after: Option<String>,
    },
    ModifyColumn {
        old_name: String,
        new_column: ColumnDefinition,
    },
    DropColumn {
        column_name: String,
    },
    AddIndex {
        index: IndexInfo,
    },
    DropIndex {
        index_name: String,
    },
}

/// Dialect-aware DDL generator for previewing and executing schema changes.
pub trait DdlGenerator: Send + Sync {
    fn generate_alter_table(
        &self,
        schema: Option<&str>,
        table: &str,
        ops: &[SchemaDiffOp],
    ) -> CoreResult<Vec<String>>;
}

/// MySQL / MariaDB DDL generator.
#[derive(Debug, Default, Clone, Copy)]
pub struct MySqlDdlGenerator;

impl DdlGenerator for MySqlDdlGenerator {
    fn generate_alter_table(
        &self,
        schema: Option<&str>,
        table: &str,
        ops: &[SchemaDiffOp],
    ) -> CoreResult<Vec<String>> {
        let engine = EngineKind::MySql;
        let qualified = engine.quote_qualified(schema, table);
        let mut stmts = Vec::with_capacity(ops.len());

        for op in ops {
            match op {
                SchemaDiffOp::AddColumn { column, after } => {
                    let mut sql = format!(
                        "ALTER TABLE {qualified} ADD COLUMN {}",
                        format_mysql_column_def(column)
                    );
                    if let Some(after_col) = after.as_deref().filter(|s| !s.is_empty()) {
                        sql.push_str(&format!(" AFTER {}", engine.quote_ident(after_col)));
                    }
                    sql.push(';');
                    stmts.push(sql);
                }
                SchemaDiffOp::ModifyColumn {
                    old_name,
                    new_column,
                } => {
                    let sql = if old_name == &new_column.name {
                        format!(
                            "ALTER TABLE {qualified} MODIFY COLUMN {};",
                            format_mysql_column_def(new_column)
                        )
                    } else {
                        format!(
                            "ALTER TABLE {qualified} CHANGE COLUMN {} {};",
                            engine.quote_ident(old_name),
                            format_mysql_column_def(new_column)
                        )
                    };
                    stmts.push(sql);
                }
                SchemaDiffOp::DropColumn { column_name } => {
                    stmts.push(format!(
                        "ALTER TABLE {qualified} DROP COLUMN {};",
                        engine.quote_ident(column_name)
                    ));
                }
                SchemaDiffOp::AddIndex { index } => {
                    if index.columns.is_empty() {
                        return Err(CoreError::InvalidConfig(format!(
                            "index '{}' must specify at least one column",
                            index.name
                        )));
                    }
                    let cols = index
                        .columns
                        .iter()
                        .map(|c| format_index_column_spec(engine, c))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let idx_type_upper = index
                        .index_type
                        .as_deref()
                        .map(|s| s.trim().to_ascii_uppercase())
                        .unwrap_or_default();
                    let prefix = match idx_type_upper.as_str() {
                        "FULLTEXT" => "FULLTEXT ",
                        "SPATIAL" => "SPATIAL ",
                        _ if index.is_unique => "UNIQUE ",
                        _ => "",
                    };
                    let using = match idx_type_upper.as_str() {
                        "HASH" => " USING HASH",
                        _ => "",
                    };
                    let comment = index
                        .comment
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .map(|c| format!(" COMMENT '{}'", c.replace('\'', "''")))
                        .unwrap_or_default();
                    stmts.push(format!(
                        "ALTER TABLE {qualified} ADD {prefix}INDEX {} ({cols}){using}{comment};",
                        engine.quote_ident(&index.name)
                    ));
                }
                SchemaDiffOp::DropIndex { index_name } => {
                    stmts.push(format!(
                        "ALTER TABLE {qualified} DROP INDEX {};",
                        engine.quote_ident(index_name)
                    ));
                }
            }
        }

        Ok(stmts)
    }
}

fn format_mysql_column_def(col: &ColumnDefinition) -> String {
    let engine = EngineKind::MySql;
    let mut parts = vec![engine.quote_ident(&col.name), col.data_type.clone()];
    if col.nullable {
        parts.push("NULL".to_string());
    } else {
        parts.push("NOT NULL".to_string());
    }
    if let Some(default) = col.default_value.as_deref().filter(|s| !s.is_empty()) {
        parts.push(format!("DEFAULT {default}"));
    }
    if col.is_auto_increment {
        parts.push("AUTO_INCREMENT".to_string());
    }
    if let Some(comment) = col.comment.as_deref().filter(|s| !s.is_empty()) {
        let escaped = comment.replace('\'', "''");
        parts.push(format!("COMMENT '{escaped}'"));
    }
    parts.join(" ")
}

/// PostgreSQL DDL generator.
#[derive(Debug, Default, Clone, Copy)]
pub struct PostgresDdlGenerator;

impl DdlGenerator for PostgresDdlGenerator {
    fn generate_alter_table(
        &self,
        schema: Option<&str>,
        table: &str,
        ops: &[SchemaDiffOp],
    ) -> CoreResult<Vec<String>> {
        let engine = EngineKind::PostgreSql;
        let qualified = engine.quote_qualified(schema, table);
        let mut stmts = Vec::with_capacity(ops.len());

        for op in ops {
            match op {
                SchemaDiffOp::AddColumn { column, .. } => {
                    let mut parts = vec![
                        format!(
                            "ALTER TABLE {qualified} ADD COLUMN {} {}",
                            engine.quote_ident(&column.name),
                            column.data_type
                        ),
                    ];
                    if !column.nullable {
                        parts.push("NOT NULL".to_string());
                    }
                    if let Some(default) = column.default_value.as_deref().filter(|s| !s.is_empty())
                    {
                        parts.push(format!("DEFAULT {default}"));
                    }
                    stmts.push(format!("{};", parts.join(" ")));
                }
                SchemaDiffOp::ModifyColumn {
                    old_name,
                    new_column,
                } => {
                    if old_name != &new_column.name {
                        stmts.push(format!(
                            "ALTER TABLE {qualified} RENAME COLUMN {} TO {};",
                            engine.quote_ident(old_name),
                            engine.quote_ident(&new_column.name)
                        ));
                    }
                    let col_ident = engine.quote_ident(&new_column.name);
                    stmts.push(format!(
                        "ALTER TABLE {qualified} ALTER COLUMN {col_ident} TYPE {};",
                        new_column.data_type
                    ));
                    if new_column.nullable {
                        stmts.push(format!(
                            "ALTER TABLE {qualified} ALTER COLUMN {col_ident} DROP NOT NULL;"
                        ));
                    } else {
                        stmts.push(format!(
                            "ALTER TABLE {qualified} ALTER COLUMN {col_ident} SET NOT NULL;"
                        ));
                    }
                    match new_column.default_value.as_deref().filter(|s| !s.is_empty()) {
                        Some(default) => stmts.push(format!(
                            "ALTER TABLE {qualified} ALTER COLUMN {col_ident} SET DEFAULT {default};"
                        )),
                        None => stmts.push(format!(
                            "ALTER TABLE {qualified} ALTER COLUMN {col_ident} DROP DEFAULT;"
                        )),
                    }
                }
                SchemaDiffOp::DropColumn { column_name } => {
                    stmts.push(format!(
                        "ALTER TABLE {qualified} DROP COLUMN {};",
                        engine.quote_ident(column_name)
                    ));
                }
                SchemaDiffOp::AddIndex { index } => {
                    if index.columns.is_empty() {
                        return Err(CoreError::InvalidConfig(format!(
                            "index '{}' must specify at least one column",
                            index.name
                        )));
                    }
                    let cols = index
                        .columns
                        .iter()
                        .map(|c| format_index_column_spec(engine, c))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let unique = if index.is_unique { "UNIQUE " } else { "" };
                    let using = index
                        .index_type
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .map(|t| format!(" USING {t}"))
                        .unwrap_or_default();
                    stmts.push(format!(
                        "CREATE {unique}INDEX {} ON {qualified}{using} ({cols});",
                        engine.quote_ident(&index.name)
                    ));
                }
                SchemaDiffOp::DropIndex { index_name } => {
                    let qualified_idx = engine.quote_qualified(schema, index_name);
                    stmts.push(format!("DROP INDEX {qualified_idx};"));
                }
            }
        }

        Ok(stmts)
    }
}

/// Dispatches DDL generation to the appropriate dialect generator for `engine`.
pub fn generate_ddl_for_engine(
    engine: EngineKind,
    schema: Option<&str>,
    table: &str,
    ops: &[SchemaDiffOp],
) -> CoreResult<Vec<String>> {
    match engine {
        EngineKind::MySql | EngineKind::MariaDb => {
            MySqlDdlGenerator.generate_alter_table(schema, table, ops)
        }
        EngineKind::PostgreSql => PostgresDdlGenerator.generate_alter_table(schema, table, ops),
    }
}

/// Formats an index column entry supporting optional trailing `ASC` / `DESC` direction
/// (e.g. `"created_at DESC"` → `` `created_at` DESC `` or `"created_at" DESC`).
fn format_index_column_spec(engine: EngineKind, raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some((col, dir)) = trimmed.rsplit_once(' ') {
        let dir_upper = dir.trim().to_ascii_uppercase();
        if matches!(dir_upper.as_str(), "ASC" | "DESC") && !col.trim().is_empty() {
            return format!("{} {dir_upper}", engine.quote_ident(col.trim()));
        }
    }
    engine.quote_ident(trimmed)
}

/// Inline data-grid row edit operation used for generating previewable DML SQL.
#[derive(Debug, Clone, PartialEq)]
pub enum RowDmlOp {
    Update {
        /// Primary key (or identifying) column-value pairs for the `WHERE` clause.
        key_columns: Vec<(String, CellValue)>,
        /// Modified column-value pairs for the `SET` clause.
        changes: Vec<(String, CellValue)>,
    },
    Insert {
        values: Vec<(String, CellValue)>,
    },
    Delete {
        /// Primary key (or identifying) column-value pairs for the `WHERE` clause.
        key_columns: Vec<(String, CellValue)>,
    },
}

/// Generates dialect-specific DML statements (`UPDATE` / `INSERT` / `DELETE`)
/// for previewing and applying inline data-grid edits.
pub fn generate_dml_for_engine(
    engine: EngineKind,
    schema: Option<&str>,
    table: &str,
    ops: &[RowDmlOp],
) -> CoreResult<Vec<String>> {
    let qualified = engine.quote_qualified(schema, table);
    let mut stmts = Vec::with_capacity(ops.len());

    for op in ops {
        match op {
            RowDmlOp::Update {
                key_columns,
                changes,
            } => {
                if key_columns.is_empty() {
                    return Err(CoreError::InvalidConfig(
                        "UPDATE requires at least one identifying key column".to_string(),
                    ));
                }
                if changes.is_empty() {
                    return Err(CoreError::InvalidConfig(
                        "UPDATE requires at least one modified column".to_string(),
                    ));
                }

                let set_clause = changes
                    .iter()
                    .map(|(col, val)| {
                        format!(
                            "{} = {}",
                            engine.quote_ident(col),
                            val.to_sql_literal(engine)
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ");

                let where_clause = format_where_predicates(engine, key_columns);
                stmts.push(format!(
                    "UPDATE {qualified} SET {set_clause} WHERE {where_clause};"
                ));
            }
            RowDmlOp::Insert { values } => {
                if values.is_empty() {
                    return Err(CoreError::InvalidConfig(
                        "INSERT requires at least one column value".to_string(),
                    ));
                }
                let cols = values
                    .iter()
                    .map(|(col, _)| engine.quote_ident(col))
                    .collect::<Vec<_>>()
                    .join(", ");
                let vals = values
                    .iter()
                    .map(|(_, val)| val.to_sql_literal(engine))
                    .collect::<Vec<_>>()
                    .join(", ");
                stmts.push(format!(
                    "INSERT INTO {qualified} ({cols}) VALUES ({vals});"
                ));
            }
            RowDmlOp::Delete { key_columns } => {
                if key_columns.is_empty() {
                    return Err(CoreError::InvalidConfig(
                        "DELETE requires at least one identifying key column".to_string(),
                    ));
                }
                let where_clause = format_where_predicates(engine, key_columns);
                stmts.push(format!("DELETE FROM {qualified} WHERE {where_clause};"));
            }
        }
    }

    Ok(stmts)
}

fn format_where_predicates(engine: EngineKind, key_columns: &[(String, CellValue)]) -> String {
    key_columns
        .iter()
        .map(|(col, val)| {
            let ident = engine.quote_ident(col);
            if val.is_null() {
                format!("{ident} IS NULL")
            } else {
                format!("{ident} = {}", val.to_sql_literal(engine))
            }
        })
        .collect::<Vec<_>>()
        .join(" AND ")
}
