use rbeaver_core::{
    ColumnDefinition, CoreResult, DdlGenerator, EngineKind, ForeignKeyInfo, IndexInfo,
    PostgresDdlGenerator, RowDmlOp, SchemaDiffOp, generate_dml_for_engine,
};

/// Generates PostgreSQL `ALTER TABLE` / `CREATE INDEX` / `DROP INDEX` DDL statements.
pub fn generate_postgres_ddl(
    schema: Option<&str>,
    table: &str,
    ops: &[SchemaDiffOp],
) -> CoreResult<Vec<String>> {
    PostgresDdlGenerator.generate_alter_table(schema, table, ops)
}

/// Generates PostgreSQL DML statements (`UPDATE` / `INSERT` / `DELETE`)
/// for inline data-grid row edits.
pub fn generate_postgres_dml(
    schema: Option<&str>,
    table: &str,
    ops: &[RowDmlOp],
) -> CoreResult<Vec<String>> {
    generate_dml_for_engine(EngineKind::PostgreSql, schema, table, ops)
}

/// Reconstructs a readable `CREATE TABLE` DDL script for a PostgreSQL table
/// from its catalog metadata (columns, primary key, foreign keys, and secondary indexes).
pub fn reconstruct_create_table_ddl(
    schema: Option<&str>,
    table: &str,
    columns: &[ColumnDefinition],
    indexes: &[IndexInfo],
    foreign_keys: &[ForeignKeyInfo],
) -> String {
    let engine = EngineKind::PostgreSql;
    let qualified = engine.quote_qualified(schema, table);

    let mut body_lines: Vec<String> = Vec::new();
    let mut pk_cols: Vec<String> = Vec::new();

    for col in columns {
        let mut line = format!("    {} {}", engine.quote_ident(&col.name), col.data_type);
        if !col.nullable {
            line.push_str(" NOT NULL");
        }
        if let Some(default) = col.default_value.as_deref().filter(|s| !s.is_empty()) {
            line.push_str(&format!(" DEFAULT {default}"));
        }
        body_lines.push(line);
        if col.is_primary_key {
            pk_cols.push(engine.quote_ident(&col.name));
        }
    }

    if !pk_cols.is_empty() {
        body_lines.push(format!("    PRIMARY KEY ({})", pk_cols.join(", ")));
    }

    for fk in foreign_keys {
        let src_cols = fk
            .columns
            .iter()
            .map(|c| engine.quote_ident(c))
            .collect::<Vec<_>>()
            .join(", ");
        let ref_table = engine.quote_qualified(fk.referenced_schema.as_deref(), &fk.referenced_table);
        let ref_cols = fk
            .referenced_columns
            .iter()
            .map(|c| engine.quote_ident(c))
            .collect::<Vec<_>>()
            .join(", ");
        let mut fk_line = format!(
            "    CONSTRAINT {} FOREIGN KEY ({src_cols}) REFERENCES {ref_table} ({ref_cols})",
            engine.quote_ident(&fk.name)
        );
        if let Some(on_update) = fk.on_update.as_deref().filter(|r| *r != "NO ACTION") {
            fk_line.push_str(&format!(" ON UPDATE {on_update}"));
        }
        if let Some(on_delete) = fk.on_delete.as_deref().filter(|r| *r != "NO ACTION") {
            fk_line.push_str(&format!(" ON DELETE {on_delete}"));
        }
        body_lines.push(fk_line);
    }

    let mut ddl = format!("CREATE TABLE {qualified} (\n{}\n);", body_lines.join(",\n"));

    for idx in indexes.iter().filter(|i| !i.is_primary) {
        if idx.columns.is_empty() {
            continue;
        }
        let cols = idx
            .columns
            .iter()
            .map(|c| engine.quote_ident(c))
            .collect::<Vec<_>>()
            .join(", ");
        let unique = if idx.is_unique { "UNIQUE " } else { "" };
        let using = idx
            .index_type
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|t| format!(" USING {t}"))
            .unwrap_or_default();
        ddl.push_str(&format!(
            "\nCREATE {unique}INDEX {} ON {qualified}{using} ({cols});",
            engine.quote_ident(&idx.name)
        ));
    }

    ddl
}
