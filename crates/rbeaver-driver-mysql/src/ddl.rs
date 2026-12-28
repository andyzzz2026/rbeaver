use rbeaver_core::{
    CoreResult, DdlGenerator, EngineKind, MySqlDdlGenerator, RowDmlOp, SchemaDiffOp,
    generate_dml_for_engine,
};

/// Generates MySQL / MariaDB `ALTER TABLE` DDL statements for schema modifications.
pub fn generate_mysql_ddl(
    schema: Option<&str>,
    table: &str,
    ops: &[SchemaDiffOp],
) -> CoreResult<Vec<String>> {
    MySqlDdlGenerator.generate_alter_table(schema, table, ops)
}

/// Generates MySQL / MariaDB DML statements (`UPDATE` / `INSERT` / `DELETE`)
/// for inline data-grid row edits.
pub fn generate_mysql_dml(
    schema: Option<&str>,
    table: &str,
    ops: &[RowDmlOp],
) -> CoreResult<Vec<String>> {
    generate_dml_for_engine(EngineKind::MySql, schema, table, ops)
}
