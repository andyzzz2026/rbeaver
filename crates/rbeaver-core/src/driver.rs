use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use crate::DEFAULT_FETCH_LIMIT;
use crate::config::{ConnectionConfig, ConnectionSecrets, EngineKind};
use crate::error::CoreResult;
use crate::metadata::{
    CheckConstraintInfo, ColumnDefinition, DatabaseInfo, EventInfo, ForeignKeyInfo, IndexInfo,
    RoutineInfo, SequenceInfo, TableInfo, TriggerInfo, ViewInfo,
};
use crate::result::ResultBatch;
use crate::schema_diff::{SchemaDiffOp, generate_ddl_for_engine};

/// Parameters for executing a SQL query with memory-safe pagination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryRequest {
    pub sql: String,
    /// Maximum number of rows to fetch in this batch (defaults to `DEFAULT_FETCH_LIMIT = 200`).
    pub fetch_limit: usize,
    /// Optional row offset for paginated fetching.
    pub offset: Option<u64>,
    /// Optional target database/schema context for this specific query.
    ///
    /// When provided, pooled drivers bind only the checked-out connection to this
    /// database without mutating the session-wide active database for other tabs.
    pub database: Option<String>,
}

impl QueryRequest {
    pub fn new(sql: impl Into<String>) -> Self {
        Self {
            sql: sql.into(),
            fetch_limit: DEFAULT_FETCH_LIMIT,
            offset: None,
            database: None,
        }
    }

    pub fn with_limit(mut self, fetch_limit: usize) -> Self {
        self.fetch_limit = fetch_limit;
        self
    }

    pub fn with_offset(mut self, offset: u64) -> Self {
        self.offset = Some(offset);
        self
    }

    pub fn with_database(mut self, database: impl Into<String>) -> Self {
        let db = database.into();
        if !db.is_empty() {
            self.database = Some(db);
        }
        self
    }

    pub fn with_optional_database(mut self, database: Option<String>) -> Self {
        self.database = database.filter(|s| !s.is_empty());
        self
    }
}

/// Factory trait implemented by each database engine driver (built-in or external).
#[async_trait]
pub trait DatabaseDriver: Send + Sync {
    fn engine(&self) -> EngineKind;

    /// Establishes a live session (potentially over an SSH tunnel).
    async fn connect(
        &self,
        config: &ConnectionConfig,
        secrets: &ConnectionSecrets,
    ) -> CoreResult<Box<dyn DatabaseSession>>;

    /// Tests connectivity and returns the server version banner string.
    async fn test_connection(
        &self,
        config: &ConnectionConfig,
        secrets: &ConnectionSecrets,
    ) -> CoreResult<String>;
}

/// Active database connection session with lazy metadata inspection,
/// cancellable streaming queries, and transaction controls.
#[async_trait]
pub trait DatabaseSession: Send + Sync {
    fn engine(&self) -> EngineKind;

    fn server_version(&self) -> &str;

    /// Fast, non-blocking check whether this session or its underlying SSH tunnel is known to be closed.
    fn is_closed(&self) -> bool {
        false
    }

    async fn ping(&self) -> CoreResult<()>;

    async fn close(&self) -> CoreResult<()>;

    async fn active_database(&self) -> CoreResult<Option<String>>;

    async fn set_active_database(&self, database: &str) -> CoreResult<()>;

    async fn list_databases(&self) -> CoreResult<Vec<DatabaseInfo>>;

    async fn list_schemas(&self, _database: &str) -> CoreResult<Vec<String>> {
        Ok(Vec::new())
    }

    async fn list_tables(&self, database: &str) -> CoreResult<Vec<TableInfo>>;

    async fn list_tables_in_db(
        &self,
        _database: &str,
        schema: &str,
    ) -> CoreResult<Vec<TableInfo>> {
        self.list_tables(schema).await
    }

    async fn list_views(&self, database: &str) -> CoreResult<Vec<ViewInfo>>;

    async fn list_views_in_db(&self, _database: &str, schema: &str) -> CoreResult<Vec<ViewInfo>> {
        self.list_views(schema).await
    }

    async fn list_columns(&self, database: &str, table: &str) -> CoreResult<Vec<ColumnDefinition>>;

    async fn list_columns_in_db(
        &self,
        _database: &str,
        schema: &str,
        table: &str,
    ) -> CoreResult<Vec<ColumnDefinition>> {
        self.list_columns(schema, table).await
    }

    async fn list_indexes(&self, database: &str, table: &str) -> CoreResult<Vec<IndexInfo>>;

    async fn list_indexes_in_db(
        &self,
        _database: &str,
        schema: &str,
        table: &str,
    ) -> CoreResult<Vec<IndexInfo>> {
        self.list_indexes(schema, table).await
    }

    /// Lists all indexes across all tables in the specified database / schema.
    async fn list_database_indexes(&self, _database: &str) -> CoreResult<Vec<IndexInfo>> {
        Ok(Vec::new())
    }

    async fn list_database_indexes_in_db(
        &self,
        _database: &str,
        schema: &str,
    ) -> CoreResult<Vec<IndexInfo>> {
        self.list_database_indexes(schema).await
    }

    async fn list_foreign_keys(
        &self,
        database: &str,
        table: &str,
    ) -> CoreResult<Vec<ForeignKeyInfo>>;

    async fn list_foreign_keys_in_db(
        &self,
        _database: &str,
        schema: &str,
        table: &str,
    ) -> CoreResult<Vec<ForeignKeyInfo>> {
        self.list_foreign_keys(schema, table).await
    }

    /// Lists CHECK constraints on the specified table.
    async fn list_check_constraints(
        &self,
        _database: &str,
        _table: &str,
    ) -> CoreResult<Vec<CheckConstraintInfo>> {
        Ok(Vec::new())
    }

    async fn list_check_constraints_in_db(
        &self,
        _database: &str,
        schema: &str,
        table: &str,
    ) -> CoreResult<Vec<CheckConstraintInfo>> {
        self.list_check_constraints(schema, table).await
    }

    async fn list_triggers(
        &self,
        database: &str,
        table: Option<&str>,
    ) -> CoreResult<Vec<TriggerInfo>>;

    async fn list_triggers_in_db(
        &self,
        _database: &str,
        schema: &str,
        table: Option<&str>,
    ) -> CoreResult<Vec<TriggerInfo>> {
        self.list_triggers(schema, table).await
    }

    async fn list_routines(&self, database: &str) -> CoreResult<Vec<RoutineInfo>>;

    async fn list_routines_in_db(
        &self,
        _database: &str,
        schema: &str,
    ) -> CoreResult<Vec<RoutineInfo>> {
        self.list_routines(schema).await
    }

    async fn list_sequences(&self, database: &str) -> CoreResult<Vec<SequenceInfo>>;

    async fn list_sequences_in_db(
        &self,
        _database: &str,
        schema: &str,
    ) -> CoreResult<Vec<SequenceInfo>> {
        self.list_sequences(schema).await
    }

    async fn list_events(&self, database: &str) -> CoreResult<Vec<EventInfo>>;

    /// Returns the `CREATE DATABASE` / `CREATE SCHEMA` DDL statement for the specified database/schema.
    async fn database_ddl(&self, database: &str) -> CoreResult<String> {
        Ok(format!(
            "-- Database / Schema: {}\n",
            self.engine().quote_ident(database)
        ))
    }

    async fn database_ddl_in_db(&self, _database: &str, schema: &str) -> CoreResult<String> {
        self.database_ddl(schema).await
    }

    /// Returns the `CREATE TABLE ...` DDL statement for the specified table.
    async fn table_ddl(&self, database: &str, table: &str) -> CoreResult<String>;

    async fn table_ddl_in_db(
        &self,
        _database: &str,
        schema: &str,
        table: &str,
    ) -> CoreResult<String> {
        self.table_ddl(schema, table).await
    }

    /// Executes a SQL statement, streaming at most `request.fetch_limit` rows
    /// and honoring `cancel` (including server-side cancellation when supported).
    async fn execute_query(
        &self,
        request: QueryRequest,
        cancel: CancellationToken,
    ) -> CoreResult<ResultBatch>;

    async fn set_auto_commit(&self, enabled: bool) -> CoreResult<()>;

    async fn commit(&self) -> CoreResult<()>;

    async fn rollback(&self) -> CoreResult<()>;

    /// Executes a batch of DML/DDL statements atomically inside a transaction.
    /// Rolls back automatically if any statement fails or is cancelled.
    /// Returns the summed `affected_rows` across all statements.
    async fn execute_transaction(
        &self,
        statements: &[String],
        in_existing_tx: bool,
        cancel: CancellationToken,
    ) -> CoreResult<u64> {
        if statements.is_empty() {
            return Ok(0);
        }

        let (begin_sql, commit_sql, rollback_sql) = if in_existing_tx {
            (
                "SAVEPOINT rbeaver_grid_persist",
                "RELEASE SAVEPOINT rbeaver_grid_persist",
                "ROLLBACK TO SAVEPOINT rbeaver_grid_persist",
            )
        } else {
            let begin = match self.engine() {
                EngineKind::MySql | EngineKind::MariaDb => "START TRANSACTION",
                EngineKind::PostgreSql => "BEGIN",
            };
            (begin, "COMMIT", "ROLLBACK")
        };

        self.execute_query(QueryRequest::new(begin_sql).with_limit(1), cancel.clone())
            .await?;

        let mut total_affected = 0u64;
        for stmt in statements {
            let trimmed = stmt.trim();
            if trimmed.is_empty() {
                continue;
            }
            match self
                .execute_query(QueryRequest::new(trimmed).with_limit(1), cancel.clone())
                .await
            {
                Ok(batch) => {
                    total_affected = total_affected.saturating_add(batch.affected_rows.unwrap_or(0));
                }
                Err(err) => {
                    let _ = self
                        .execute_query(
                            QueryRequest::new(rollback_sql).with_limit(1),
                            CancellationToken::new(),
                        )
                        .await;
                    return Err(err);
                }
            }
        }

        self.execute_query(
            QueryRequest::new(commit_sql).with_limit(1),
            CancellationToken::new(),
        )
        .await?;

        Ok(total_affected)
    }

    /// Generates dialect-specific DDL statements for previewing schema changes.
    fn generate_ddl(
        &self,
        schema: Option<&str>,
        table: &str,
        ops: &[SchemaDiffOp],
    ) -> CoreResult<Vec<String>> {
        generate_ddl_for_engine(self.engine(), schema, table, ops)
    }
}
