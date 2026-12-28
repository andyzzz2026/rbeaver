use std::collections::BTreeMap;
use std::time::Instant;

use async_trait::async_trait;
use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Opts, OptsBuilder, Row, SslOpts, Value};
use rbeaver_core::{
    CheckConstraintInfo, ColumnDefinition, ConnectionConfig, ConnectionSecrets, CoreError,
    CoreResult, DatabaseDriver, DatabaseInfo, DatabaseSession, EngineKind, EventInfo,
    ForeignKeyInfo, IndexInfo, QueryRequest, ResultBatch, RoutineInfo, RoutineKind, SequenceInfo,
    SshTunnel, TableInfo, TlsMode, TriggerInfo, ViewInfo, check_read_only,
};
use tokio::sync::{Mutex, RwLock};
use tokio_util::sync::CancellationToken;

use crate::types::{column_to_meta, mysql_value_to_cell};

/// Pure-Rust MySQL & MariaDB driver built on `mysql_async` + `rustls`.
#[derive(Debug, Clone, Copy)]
pub struct MySqlDriver {
    engine: EngineKind,
}

impl Default for MySqlDriver {
    fn default() -> Self {
        Self::mysql()
    }
}

impl MySqlDriver {
    pub const fn new(engine: EngineKind) -> Self {
        Self { engine }
    }

    pub const fn mysql() -> Self {
        Self {
            engine: EngineKind::MySql,
        }
    }

    pub const fn mariadb() -> Self {
        Self {
            engine: EngineKind::MariaDb,
        }
    }
}

#[async_trait]
impl DatabaseDriver for MySqlDriver {
    fn engine(&self) -> EngineKind {
        self.engine
    }

    async fn connect(
        &self,
        config: &ConnectionConfig,
        secrets: &ConnectionSecrets,
    ) -> CoreResult<Box<dyn DatabaseSession>> {
        let session = MySqlSession::connect(config, secrets).await?;
        Ok(Box::new(session))
    }

    async fn test_connection(
        &self,
        config: &ConnectionConfig,
        secrets: &ConnectionSecrets,
    ) -> CoreResult<String> {
        let session = MySqlSession::connect(config, secrets).await?;
        let version = session.server_version().to_string();
        let _ = session.close().await;
        Ok(version)
    }
}

/// Active MySQL / MariaDB connection session with optional SSH tunnel.
pub struct MySqlSession {
    engine: EngineKind,
    server_version: String,
    read_only: bool,
    connection_id: u32,
    control_opts: Opts,
    conn: Mutex<Option<Conn>>,
    active_db: RwLock<Option<String>>,
    tunnel: Mutex<Option<SshTunnel>>,
}

impl MySqlSession {
    pub async fn connect(
        config: &ConnectionConfig,
        secrets: &ConnectionSecrets,
    ) -> CoreResult<Self> {
        if !matches!(config.engine, EngineKind::MySql | EngineKind::MariaDb) {
            return Err(CoreError::InvalidConfig(format!(
                "MySqlDriver cannot connect to engine {}",
                config.engine
            )));
        }

        let tunnel = match &config.ssh_tunnel {
            Some(ssh_cfg) => {
                let t = SshTunnel::start(ssh_cfg, secrets, &config.host, config.port).await?;
                Some(t)
            }
            None => None,
        };

        let (connect_host, connect_port) = match &tunnel {
            Some(t) => (t.local_host().to_string(), t.local_port()),
            None => (config.host.clone(), config.port),
        };

        let (mut conn, opts) =
            connect_with_tls(config, secrets, &connect_host, connect_port).await?;

        let connection_id = conn.id();
        let version: String = conn
            .query_first("SELECT VERSION()")
            .await
            .map_err(map_mysql_err)?
            .unwrap_or_else(|| {
                let (maj, min, patch) = conn.server_version();
                format!("{maj}.{min}.{patch}")
            });

        let active_db: Option<String> = conn
            .query_first("SELECT DATABASE()")
            .await
            .map_err(map_mysql_err)?
            .flatten();

        Ok(Self {
            engine: config.engine,
            server_version: version,
            read_only: config.read_only,
            connection_id,
            control_opts: opts,
            conn: Mutex::new(Some(conn)),
            active_db: RwLock::new(active_db),
            tunnel: Mutex::new(tunnel),
        })
    }
}

fn closed_err() -> CoreError {
    CoreError::ConnectionFailed("MySQL session is closed".to_string())
}

#[async_trait]
impl DatabaseSession for MySqlSession {
    fn engine(&self) -> EngineKind {
        self.engine
    }

    fn server_version(&self) -> &str {
        &self.server_version
    }

    async fn ping(&self) -> CoreResult<()> {
        let mut guard = self.conn.lock().await;
        let conn = guard.as_mut().ok_or_else(closed_err)?;
        conn.ping().await.map_err(map_mysql_err)
    }

    async fn close(&self) -> CoreResult<()> {
        if let Some(conn) = self.conn.lock().await.take() {
            let _ = conn.disconnect().await;
        }
        if let Some(tunnel) = self.tunnel.lock().await.take() {
            let _ = tunnel.close().await;
        }
        Ok(())
    }

    async fn active_database(&self) -> CoreResult<Option<String>> {
        Ok(self.active_db.read().await.clone())
    }

    async fn set_active_database(&self, database: &str) -> CoreResult<()> {
        let db_sql = format!("USE {}", self.engine.quote_ident(database));
        {
            let mut guard = self.conn.lock().await;
            let conn = guard.as_mut().ok_or_else(closed_err)?;
            conn.query_drop(db_sql).await.map_err(map_mysql_err)?;
        }
        *self.active_db.write().await = Some(database.to_string());
        Ok(())
    }

    async fn list_databases(&self) -> CoreResult<Vec<DatabaseInfo>> {
        let mut guard = self.conn.lock().await;
        let conn = guard.as_mut().ok_or_else(closed_err)?;
        let sql = "SELECT SCHEMA_NAME, DEFAULT_CHARACTER_SET_NAME, DEFAULT_COLLATION_NAME \
                   FROM information_schema.SCHEMATA \
                   ORDER BY SCHEMA_NAME";
        match conn
            .query_map(
                sql,
                |(name, charset, collation): (String, Option<String>, Option<String>)| {
                    DatabaseInfo {
                        name,
                        charset,
                        collation,
                        owner: None,
                        size_bytes: None,
                    }
                },
            )
            .await
        {
            Ok(dbs) => Ok(dbs),
            Err(_) => {
                let names: Vec<String> =
                    conn.query("SHOW DATABASES").await.map_err(map_mysql_err)?;
                Ok(names
                    .into_iter()
                    .map(|name| DatabaseInfo {
                        name,
                        charset: None,
                        collation: None,
                        owner: None,
                        size_bytes: None,
                    })
                    .collect())
            }
        }
    }

    async fn list_tables(&self, database: &str) -> CoreResult<Vec<TableInfo>> {
        let mut guard = self.conn.lock().await;
        let conn = guard.as_mut().ok_or_else(closed_err)?;
        let sql = "SELECT TABLE_SCHEMA, TABLE_NAME, ENGINE, AUTO_INCREMENT, TABLE_ROWS, \
                          DATA_LENGTH, INDEX_LENGTH, TABLE_COLLATION, TABLE_COMMENT \
                   FROM information_schema.TABLES \
                   WHERE TABLE_SCHEMA = ? AND TABLE_TYPE = 'BASE TABLE' \
                   ORDER BY TABLE_NAME";
        let rows: Vec<Row> = conn.exec(sql, (database,)).await.map_err(map_mysql_err)?;
        let mut tables = Vec::with_capacity(rows.len());
        for row in rows {
            tables.push(TableInfo {
                schema: row.get(0).unwrap_or_default(),
                name: row.get(1).unwrap_or_default(),
                engine: row.get::<Option<String>, _>(2).flatten(),
                auto_increment: row.get::<Option<u64>, _>(3).flatten(),
                row_estimate: row.get::<Option<u64>, _>(4).flatten(),
                data_length: row.get::<Option<u64>, _>(5).flatten(),
                index_length: row.get::<Option<u64>, _>(6).flatten(),
                collation: row.get::<Option<String>, _>(7).flatten(),
                comment: row
                    .get::<Option<String>, _>(8)
                    .flatten()
                    .filter(|s| !s.is_empty()),
            });
        }
        Ok(tables)
    }

    async fn list_views(&self, database: &str) -> CoreResult<Vec<ViewInfo>> {
        let mut guard = self.conn.lock().await;
        let conn = guard.as_mut().ok_or_else(closed_err)?;
        let sql = "SELECT TABLE_SCHEMA, TABLE_NAME, VIEW_DEFINITION \
                   FROM information_schema.VIEWS \
                   WHERE TABLE_SCHEMA = ? \
                   ORDER BY TABLE_NAME";
        let rows: Vec<Row> = conn.exec(sql, (database,)).await.map_err(map_mysql_err)?;
        let mut views = Vec::with_capacity(rows.len());
        for row in rows {
            views.push(ViewInfo {
                schema: row.get(0).unwrap_or_default(),
                name: row.get(1).unwrap_or_default(),
                definition: row.get::<Option<String>, _>(2).flatten(),
                is_materialized: false,
            });
        }
        Ok(views)
    }

    async fn list_columns(&self, database: &str, table: &str) -> CoreResult<Vec<ColumnDefinition>> {
        let mut guard = self.conn.lock().await;
        let conn = guard.as_mut().ok_or_else(closed_err)?;
        let sql = "SELECT COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE, COLUMN_DEFAULT, \
                          COLUMN_KEY, EXTRA, COLUMN_COMMENT, ORDINAL_POSITION \
                   FROM information_schema.COLUMNS \
                   WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? \
                   ORDER BY ORDINAL_POSITION";
        let rows: Vec<Row> = conn
            .exec(sql, (database, table))
            .await
            .map_err(map_mysql_err)?;
        let mut cols = Vec::with_capacity(rows.len());
        for row in rows {
            let is_nullable: String = row.get(2).unwrap_or_else(|| "YES".to_string());
            let column_key: String = row.get(4).unwrap_or_default();
            let extra: Option<String> = row
                .get::<Option<String>, _>(5)
                .flatten()
                .filter(|s| !s.is_empty());
            let is_auto_increment = extra
                .as_deref()
                .is_some_and(|e| e.to_ascii_lowercase().contains("auto_increment"));

            cols.push(ColumnDefinition {
                name: row.get(0).unwrap_or_default(),
                data_type: row.get(1).unwrap_or_default(),
                nullable: is_nullable.eq_ignore_ascii_case("YES"),
                default_value: row.get::<Option<String>, _>(3).flatten(),
                is_primary_key: column_key.eq_ignore_ascii_case("PRI"),
                is_auto_increment,
                extra,
                comment: row
                    .get::<Option<String>, _>(6)
                    .flatten()
                    .filter(|s| !s.is_empty()),
                ordinal_position: row.get::<u32, _>(7).unwrap_or(0),
            });
        }
        Ok(cols)
    }

    async fn list_indexes(&self, database: &str, table: &str) -> CoreResult<Vec<IndexInfo>> {
        let mut guard = self.conn.lock().await;
        let conn = guard.as_mut().ok_or_else(closed_err)?;
        let sql = "SELECT INDEX_NAME, TABLE_NAME, COLUMN_NAME, NON_UNIQUE, \
                          INDEX_TYPE, INDEX_COMMENT \
                   FROM information_schema.STATISTICS \
                   WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? \
                   ORDER BY INDEX_NAME, SEQ_IN_INDEX";
        let rows: Vec<Row> = conn
            .exec(sql, (database, table))
            .await
            .map_err(map_mysql_err)?;
        let mut grouped: BTreeMap<String, IndexInfo> = BTreeMap::new();
        for row in rows {
            let index_name: String = row.get(0).unwrap_or_default();
            let table_name: String = row.get(1).unwrap_or_default();
            let col_name: Option<String> = row.get::<Option<String>, _>(2).flatten();
            let non_unique: i64 = row.get(3).unwrap_or(1);
            let index_type: Option<String> = row.get::<Option<String>, _>(4).flatten();
            let comment: Option<String> = row
                .get::<Option<String>, _>(5)
                .flatten()
                .filter(|s| !s.is_empty());

            let entry = grouped.entry(index_name.clone()).or_insert_with(|| IndexInfo {
                is_primary: index_name.eq_ignore_ascii_case("PRIMARY"),
                is_unique: non_unique == 0,
                name: index_name,
                table_name,
                columns: Vec::new(),
                index_type,
                comment,
            });
            if let Some(c) = col_name {
                entry.columns.push(c);
            }
        }
        Ok(grouped.into_values().collect())
    }

    async fn list_foreign_keys(
        &self,
        database: &str,
        table: &str,
    ) -> CoreResult<Vec<ForeignKeyInfo>> {
        let mut guard = self.conn.lock().await;
        let conn = guard.as_mut().ok_or_else(closed_err)?;
        let sql = "SELECT kcu.CONSTRAINT_NAME, kcu.TABLE_NAME, kcu.COLUMN_NAME, \
                          kcu.REFERENCED_TABLE_SCHEMA, kcu.REFERENCED_TABLE_NAME, \
                          kcu.REFERENCED_COLUMN_NAME, rc.UPDATE_RULE, rc.DELETE_RULE \
                   FROM information_schema.KEY_COLUMN_USAGE kcu \
                   JOIN information_schema.REFERENTIAL_CONSTRAINTS rc \
                     ON kcu.CONSTRAINT_SCHEMA = rc.CONSTRAINT_SCHEMA \
                    AND kcu.CONSTRAINT_NAME = rc.CONSTRAINT_NAME \
                    AND kcu.TABLE_NAME = rc.TABLE_NAME \
                   WHERE kcu.TABLE_SCHEMA = ? AND kcu.TABLE_NAME = ? \
                     AND kcu.REFERENCED_TABLE_NAME IS NOT NULL \
                   ORDER BY kcu.CONSTRAINT_NAME, kcu.ORDINAL_POSITION";
        let rows: Vec<Row> = conn
            .exec(sql, (database, table))
            .await
            .map_err(map_mysql_err)?;
        let mut grouped: BTreeMap<String, ForeignKeyInfo> = BTreeMap::new();
        for row in rows {
            let fk_name: String = row.get(0).unwrap_or_default();
            let table_name: String = row.get(1).unwrap_or_default();
            let col_name: String = row.get(2).unwrap_or_default();
            let ref_schema: Option<String> = row.get::<Option<String>, _>(3).flatten();
            let ref_table: String = row.get(4).unwrap_or_default();
            let ref_col: String = row.get(5).unwrap_or_default();
            let on_update: Option<String> = row.get::<Option<String>, _>(6).flatten();
            let on_delete: Option<String> = row.get::<Option<String>, _>(7).flatten();

            let entry = grouped
                .entry(fk_name.clone())
                .or_insert_with(|| ForeignKeyInfo {
                    name: fk_name,
                    table_name,
                    columns: Vec::new(),
                    referenced_schema: ref_schema,
                    referenced_table: ref_table,
                    referenced_columns: Vec::new(),
                    on_update,
                    on_delete,
                });
            entry.columns.push(col_name);
            entry.referenced_columns.push(ref_col);
        }
        Ok(grouped.into_values().collect())
    }

    async fn list_triggers(
        &self,
        database: &str,
        table: Option<&str>,
    ) -> CoreResult<Vec<TriggerInfo>> {
        let mut guard = self.conn.lock().await;
        let conn = guard.as_mut().ok_or_else(closed_err)?;
        let rows: Vec<Row> = if let Some(t) = table {
            let sql = "SELECT TRIGGER_NAME, EVENT_OBJECT_TABLE, ACTION_TIMING, \
                              EVENT_MANIPULATION, ACTION_STATEMENT \
                       FROM information_schema.TRIGGERS \
                       WHERE TRIGGER_SCHEMA = ? AND EVENT_OBJECT_TABLE = ? \
                       ORDER BY TRIGGER_NAME";
            conn.exec(sql, (database, t)).await.map_err(map_mysql_err)?
        } else {
            let sql = "SELECT TRIGGER_NAME, EVENT_OBJECT_TABLE, ACTION_TIMING, \
                              EVENT_MANIPULATION, ACTION_STATEMENT \
                       FROM information_schema.TRIGGERS \
                       WHERE TRIGGER_SCHEMA = ? \
                       ORDER BY TRIGGER_NAME";
            conn.exec(sql, (database,)).await.map_err(map_mysql_err)?
        };

        let mut triggers = Vec::with_capacity(rows.len());
        for row in rows {
            triggers.push(TriggerInfo {
                name: row.get(0).unwrap_or_default(),
                table_name: row.get(1).unwrap_or_default(),
                timing: row.get(2).unwrap_or_default(),
                event: row.get(3).unwrap_or_default(),
                definition: row.get::<Option<String>, _>(4).flatten(),
            });
        }
        Ok(triggers)
    }

    async fn list_routines(&self, database: &str) -> CoreResult<Vec<RoutineInfo>> {
        let mut guard = self.conn.lock().await;
        let conn = guard.as_mut().ok_or_else(closed_err)?;
        let sql = "SELECT ROUTINE_SCHEMA, ROUTINE_NAME, ROUTINE_TYPE, \
                          DTD_IDENTIFIER, ROUTINE_DEFINITION \
                   FROM information_schema.ROUTINES \
                   WHERE ROUTINE_SCHEMA = ? \
                   ORDER BY ROUTINE_NAME";
        let rows: Vec<Row> = conn.exec(sql, (database,)).await.map_err(map_mysql_err)?;
        let mut routines = Vec::with_capacity(rows.len());
        for row in rows {
            let rtype: String = row.get(2).unwrap_or_default();
            let kind = if rtype.eq_ignore_ascii_case("FUNCTION") {
                RoutineKind::Function
            } else {
                RoutineKind::Procedure
            };
            routines.push(RoutineInfo {
                schema: row.get(0).unwrap_or_default(),
                name: row.get(1).unwrap_or_default(),
                kind,
                return_type: row.get::<Option<String>, _>(3).flatten(),
                definition: row.get::<Option<String>, _>(4).flatten(),
            });
        }
        Ok(routines)
    }

    async fn list_sequences(&self, database: &str) -> CoreResult<Vec<SequenceInfo>> {
        if self.engine != EngineKind::MariaDb {
            return Ok(Vec::new());
        }
        let mut guard = self.conn.lock().await;
        let conn = guard.as_mut().ok_or_else(closed_err)?;
        let sql = "SELECT TABLE_SCHEMA, TABLE_NAME \
                   FROM information_schema.TABLES \
                   WHERE TABLE_SCHEMA = ? AND TABLE_TYPE = 'SEQUENCE' \
                   ORDER BY TABLE_NAME";
        let rows: Vec<Row> = conn.exec(sql, (database,)).await.map_err(map_mysql_err)?;
        Ok(rows
            .into_iter()
            .map(|row| SequenceInfo {
                schema: row.get(0).unwrap_or_default(),
                name: row.get(1).unwrap_or_default(),
                start_value: None,
                increment_by: None,
                min_value: None,
                max_value: None,
                current_value: None,
            })
            .collect())
    }

    async fn list_events(&self, database: &str) -> CoreResult<Vec<EventInfo>> {
        let mut guard = self.conn.lock().await;
        let conn = guard.as_mut().ok_or_else(closed_err)?;
        let sql = "SELECT EVENT_SCHEMA, EVENT_NAME, STATUS, \
                          COALESCE(CONCAT('EVERY ', INTERVAL_VALUE, ' ', INTERVAL_FIELD), \
                                   CAST(EXECUTE_AT AS CHAR)) AS SCHEDULE, \
                          EVENT_DEFINITION \
                   FROM information_schema.EVENTS \
                   WHERE EVENT_SCHEMA = ? \
                   ORDER BY EVENT_NAME";
        let rows: Vec<Row> = conn.exec(sql, (database,)).await.map_err(map_mysql_err)?;
        Ok(rows
            .into_iter()
            .map(|row| EventInfo {
                schema: row.get(0).unwrap_or_default(),
                name: row.get(1).unwrap_or_default(),
                status: row.get::<Option<String>, _>(2).flatten(),
                schedule: row.get::<Option<String>, _>(3).flatten(),
                definition: row.get::<Option<String>, _>(4).flatten(),
            })
            .collect())
    }

    async fn list_database_indexes(&self, database: &str) -> CoreResult<Vec<IndexInfo>> {
        let mut guard = self.conn.lock().await;
        let conn = guard.as_mut().ok_or_else(closed_err)?;
        let sql = "SELECT INDEX_NAME, TABLE_NAME, COLUMN_NAME, NON_UNIQUE, \
                          INDEX_TYPE, INDEX_COMMENT \
                   FROM information_schema.STATISTICS \
                   WHERE TABLE_SCHEMA = ? \
                   ORDER BY TABLE_NAME, INDEX_NAME, SEQ_IN_INDEX";
        let rows: Vec<Row> = conn.exec(sql, (database,)).await.map_err(map_mysql_err)?;
        let mut grouped: BTreeMap<(String, String), IndexInfo> = BTreeMap::new();
        for row in rows {
            let index_name: String = row.get(0).unwrap_or_default();
            let table_name: String = row.get(1).unwrap_or_default();
            let col_name: Option<String> = row.get::<Option<String>, _>(2).flatten();
            let non_unique: i64 = row.get(3).unwrap_or(1);
            let index_type: Option<String> = row.get::<Option<String>, _>(4).flatten();
            let comment: Option<String> = row
                .get::<Option<String>, _>(5)
                .flatten()
                .filter(|s| !s.is_empty());

            let key = (table_name.clone(), index_name.clone());
            let entry = grouped.entry(key).or_insert_with(|| IndexInfo {
                is_primary: index_name.eq_ignore_ascii_case("PRIMARY"),
                is_unique: non_unique == 0,
                name: index_name,
                table_name,
                columns: Vec::new(),
                index_type,
                comment,
            });
            if let Some(c) = col_name {
                entry.columns.push(c);
            }
        }
        Ok(grouped.into_values().collect())
    }

    async fn list_check_constraints(
        &self,
        database: &str,
        table: &str,
    ) -> CoreResult<Vec<CheckConstraintInfo>> {
        let mut guard = self.conn.lock().await;
        let conn = guard.as_mut().ok_or_else(closed_err)?;
        let sql = "SELECT tc.CONSTRAINT_NAME, tc.TABLE_NAME, cc.CHECK_CLAUSE \
                   FROM information_schema.TABLE_CONSTRAINTS tc \
                   JOIN information_schema.CHECK_CONSTRAINTS cc \
                     ON tc.CONSTRAINT_SCHEMA = cc.CONSTRAINT_SCHEMA \
                    AND tc.CONSTRAINT_NAME = cc.CONSTRAINT_NAME \
                   WHERE tc.TABLE_SCHEMA = ? AND tc.TABLE_NAME = ? \
                     AND tc.CONSTRAINT_TYPE = 'CHECK' \
                   ORDER BY tc.CONSTRAINT_NAME";
        match conn.exec::<Row, _, _>(sql, (database, table)).await {
            Ok(rows) => Ok(rows
                .into_iter()
                .map(|row| CheckConstraintInfo {
                    name: row.get(0).unwrap_or_default(),
                    table_name: row.get(1).unwrap_or_default(),
                    expression: row.get(2).unwrap_or_default(),
                })
                .collect()),
            // Older MySQL (< 8.0.16) lacks CHECK_CONSTRAINTS table; return empty gracefully.
            Err(_) => Ok(Vec::new()),
        }
    }

    async fn database_ddl(&self, database: &str) -> CoreResult<String> {
        let quoted = self.engine.quote_ident(database);
        let sql = format!("SHOW CREATE DATABASE {quoted}");
        let mut guard = self.conn.lock().await;
        let conn = guard.as_mut().ok_or_else(closed_err)?;
        let row: Option<Row> = conn.query_first(sql).await.map_err(map_mysql_err)?;
        let Some(row) = row else {
            return Ok(format!("CREATE DATABASE {quoted};"));
        };
        let ddl: String = row.get(1).unwrap_or_else(|| format!("CREATE DATABASE {quoted};"));
        Ok(ddl)
    }

    async fn table_ddl(&self, database: &str, table: &str) -> CoreResult<String> {
        let qualified = self.engine.quote_qualified(Some(database), table);
        let sql = format!("SHOW CREATE TABLE {qualified}");
        let mut guard = self.conn.lock().await;
        let conn = guard.as_mut().ok_or_else(closed_err)?;
        let row: Option<Row> = conn.query_first(sql).await.map_err(map_mysql_err)?;
        let row = row.ok_or_else(|| CoreError::QueryFailed {
            message: "SHOW CREATE TABLE returned no rows".to_string(),
            code: None,
            sql_state: None,
        })?;
        let ddl: String = row.get(1).unwrap_or_default();
        Ok(ddl)
    }

    async fn execute_query(
        &self,
        request: QueryRequest,
        cancel: CancellationToken,
    ) -> CoreResult<ResultBatch> {
        check_read_only(&request.sql, self.read_only)?;
        if cancel.is_cancelled() {
            return Err(CoreError::Cancelled);
        }

        // Spawn a background watcher that sends `KILL QUERY <connection_id>` on a
        // separate control connection if `cancel` fires while the query is in flight.
        let done_signal = CancellationToken::new();
        let kill_watcher = {
            let cancel_clone = cancel.clone();
            let done_clone = done_signal.clone();
            let control_opts = self.control_opts.clone();
            let target_id = self.connection_id;
            tokio::spawn(async move {
                tokio::select! {
                    _ = done_clone.cancelled() => {}
                    _ = cancel_clone.cancelled() => {
                        if let Ok(mut ctrl) = Conn::new(control_opts).await {
                            let _ = ctrl.query_drop(format!("KILL QUERY {target_id}")).await;
                            let _ = ctrl.disconnect().await;
                        }
                    }
                }
            })
        };

        let result = async {
            let mut guard = self.conn.lock().await;
            let conn = guard.as_mut().ok_or_else(closed_err)?;

            let exec_start = Instant::now();
            let mut query_result = tokio::select! {
                _ = cancel.cancelled() => return Err(CoreError::Cancelled),
                res = conn.query_iter(&request.sql) => res.map_err(map_mysql_err)?,
            };
            let execution_time_ms = exec_start.elapsed().as_millis() as u64;

            let col_metas: Vec<_> = query_result
                .columns_ref()
                .iter()
                .map(column_to_meta)
                .collect();

            if col_metas.is_empty() {
                let affected = query_result.affected_rows();
                let _ = query_result.drop_result().await;
                return Ok(ResultBatch::from_affected_rows(affected, execution_time_ms));
            }

            let fetch_start = Instant::now();
            let limit = request.fetch_limit;
            let skip_offset = request.offset.unwrap_or(0);
            let col_types: Vec<_> = col_metas.iter().map(|c| c.data_type).collect();
            let mut batch = ResultBatch::new(col_metas, limit.min(1024));

            let mut skipped = 0u64;
            let mut fetched = 0usize;
            let mut has_more = false;

            while let Some(row) = tokio::select! {
                _ = cancel.cancelled() => {
                    let _ = query_result.drop_result().await;
                    return Err(CoreError::Cancelled);
                }
                next = query_result.next() => next.map_err(map_mysql_err)?,
            } {
                if skipped < skip_offset {
                    skipped += 1;
                    continue;
                }
                if fetched >= limit {
                    has_more = true;
                    break;
                }
                let raw_values = row.unwrap_raw();
                let mut cells = Vec::with_capacity(col_types.len());
                for (opt_val, &col_type) in raw_values.into_iter().zip(col_types.iter()) {
                    let val = opt_val.unwrap_or(Value::NULL);
                    cells.push(mysql_value_to_cell(val, col_type));
                }
                batch.push_row(cells)?;
                fetched += 1;
            }

            let _ = query_result.drop_result().await;

            batch.has_more = has_more;
            batch.execution_time_ms = execution_time_ms;
            batch.fetch_time_ms = fetch_start.elapsed().as_millis() as u64;
            Ok(batch)
        }
        .await;

        done_signal.cancel();
        kill_watcher.abort();
        result
    }

    async fn set_auto_commit(&self, enabled: bool) -> CoreResult<()> {
        let val = if enabled { 1 } else { 0 };
        let mut guard = self.conn.lock().await;
        let conn = guard.as_mut().ok_or_else(closed_err)?;
        conn.query_drop(format!("SET autocommit = {val}"))
            .await
            .map_err(map_mysql_err)
    }

    async fn commit(&self) -> CoreResult<()> {
        let mut guard = self.conn.lock().await;
        let conn = guard.as_mut().ok_or_else(closed_err)?;
        conn.query_drop("COMMIT").await.map_err(map_mysql_err)
    }

    async fn rollback(&self) -> CoreResult<()> {
        let mut guard = self.conn.lock().await;
        let conn = guard.as_mut().ok_or_else(closed_err)?;
        conn.query_drop("ROLLBACK").await.map_err(map_mysql_err)
    }
}

fn build_opts(
    config: &ConnectionConfig,
    secrets: &ConnectionSecrets,
    host: &str,
    port: u16,
    ssl_opts: Option<SslOpts>,
) -> Opts {
    let mut builder = OptsBuilder::default()
        .ip_or_hostname(host)
        .tcp_port(port)
        .user(Some(config.username.as_str()))
        .pass(secrets.db_password.as_deref())
        .db_name(config.default_database.as_deref())
        .ssl_opts(ssl_opts);
    builder = builder.tcp_nodelay(true);
    Opts::from(builder)
}

async fn connect_with_tls(
    config: &ConnectionConfig,
    secrets: &ConnectionSecrets,
    host: &str,
    port: u16,
) -> CoreResult<(Conn, Opts)> {
    match config.tls_mode {
        TlsMode::Disable => {
            let opts = build_opts(config, secrets, host, port, None);
            let conn = Conn::new(opts.clone()).await.map_err(map_mysql_connect_err)?;
            Ok((conn, opts))
        }
        TlsMode::Prefer => {
            let tls_ssl = SslOpts::default()
                .with_danger_accept_invalid_certs(true)
                .with_danger_skip_domain_validation(true);
            let tls_opts = build_opts(config, secrets, host, port, Some(tls_ssl));
            match Conn::new(tls_opts.clone()).await {
                Ok(conn) => Ok((conn, tls_opts)),
                Err(tls_err) => {
                    tracing::debug!(
                        "MySQL TLS preferred handshake failed ({tls_err}); falling back to plaintext"
                    );
                    let plain_opts = build_opts(config, secrets, host, port, None);
                    let conn = Conn::new(plain_opts.clone())
                        .await
                        .map_err(map_mysql_connect_err)?;
                    Ok((conn, plain_opts))
                }
            }
        }
        TlsMode::Require => {
            let ssl = SslOpts::default()
                .with_danger_accept_invalid_certs(true)
                .with_danger_skip_domain_validation(true);
            let opts = build_opts(config, secrets, host, port, Some(ssl));
            let conn = Conn::new(opts.clone()).await.map_err(map_mysql_connect_err)?;
            Ok((conn, opts))
        }
        TlsMode::VerifyCa => {
            let ssl = SslOpts::default().with_danger_skip_domain_validation(true);
            let opts = build_opts(config, secrets, host, port, Some(ssl));
            let conn = Conn::new(opts.clone()).await.map_err(map_mysql_connect_err)?;
            Ok((conn, opts))
        }
        TlsMode::VerifyFull => {
            let ssl = SslOpts::default();
            let opts = build_opts(config, secrets, host, port, Some(ssl));
            let conn = Conn::new(opts.clone()).await.map_err(map_mysql_connect_err)?;
            Ok((conn, opts))
        }
    }
}

fn map_mysql_connect_err(err: mysql_async::Error) -> CoreError {
    match &err {
        mysql_async::Error::Server(srv) if srv.code == 1045 || srv.code == 1044 => {
            CoreError::AuthenticationFailed(srv.message.clone())
        }
        _ => CoreError::ConnectionFailed(err.to_string()),
    }
}

fn map_mysql_err(err: mysql_async::Error) -> CoreError {
    match err {
        mysql_async::Error::Server(srv) => {
            if srv.code == 1317 {
                // ER_QUERY_INTERRUPTED (1317): caused by KILL QUERY
                return CoreError::Cancelled;
            }
            CoreError::QueryFailed {
                message: srv.message,
                code: Some(srv.code.to_string()),
                sql_state: Some(srv.state),
            }
        }
        other => CoreError::QueryFailed {
            message: other.to_string(),
            code: None,
            sql_state: None,
        },
    }
}
