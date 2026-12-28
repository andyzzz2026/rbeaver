use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use async_trait::async_trait;
use compact_str::CompactString;
use futures::{TryStreamExt, pin_mut};
use rbeaver_core::{
    CheckConstraintInfo, ColumnDefinition, ColumnMeta, ConnectionConfig, ConnectionSecrets,
    CoreError, CoreResult, DatabaseDriver, DatabaseInfo, DatabaseSession, EngineKind, EventInfo,
    ForeignKeyInfo, IndexInfo, QueryRequest, ResultBatch, RoutineInfo, RoutineKind, SequenceInfo,
    SshTunnel, TableInfo, TlsMode, TriggerInfo, ViewInfo, check_read_only,
};
use tokio::sync::{Mutex, RwLock};
use tokio::task::JoinHandle;
use tokio_postgres::types::ToSql;
use tokio_postgres::{CancelToken, Client, Config, NoTls};
use tokio_util::sync::CancellationToken;

use crate::ddl::reconstruct_create_table_ddl;
use crate::tls::build_rustls_connector;
use crate::types::{decode_pg_cell, map_pg_type};

/// Pure-Rust PostgreSQL driver built on `tokio-postgres` + `tokio-postgres-rustls`.
#[derive(Debug, Default, Clone, Copy)]
pub struct PostgresDriver;

impl PostgresDriver {
    pub const fn new() -> Self {
        Self
    }
}

#[async_trait]
impl DatabaseDriver for PostgresDriver {
    fn engine(&self) -> EngineKind {
        EngineKind::PostgreSql
    }

    async fn connect(
        &self,
        config: &ConnectionConfig,
        secrets: &ConnectionSecrets,
    ) -> CoreResult<Box<dyn DatabaseSession>> {
        let session = PostgresSession::connect(config, secrets).await?;
        Ok(Box::new(session))
    }

    async fn test_connection(
        &self,
        config: &ConnectionConfig,
        secrets: &ConnectionSecrets,
    ) -> CoreResult<String> {
        let session = PostgresSession::connect(config, secrets).await?;
        let version = session.server_version().to_string();
        let _ = session.close().await;
        Ok(version)
    }
}

struct PgClientState {
    client: Arc<Client>,
    cancel_token: CancelToken,
    tls_active: bool,
    conn_task: JoinHandle<()>,
}

/// Active PostgreSQL connection session with optional SSH tunnel.
pub struct PostgresSession {
    server_version: String,
    read_only: bool,
    base_config: ConnectionConfig,
    secrets: ConnectionSecrets,
    connect_host: String,
    connect_port: u16,
    state: RwLock<Option<PgClientState>>,
    active_db: RwLock<Option<String>>,
    auto_commit: AtomicBool,
    in_transaction: AtomicBool,
    tunnel: Mutex<Option<SshTunnel>>,
}

impl PostgresSession {
    pub async fn connect(
        config: &ConnectionConfig,
        secrets: &ConnectionSecrets,
    ) -> CoreResult<Self> {
        if config.engine != EngineKind::PostgreSql {
            return Err(CoreError::InvalidConfig(format!(
                "PostgresDriver cannot connect to engine {}",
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

        let initial_db = config
            .default_database
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or("postgres");

        let client_state =
            open_pg_client(config, secrets, &connect_host, connect_port, initial_db).await?;

        let version: String = client_state
            .client
            .query_one("SELECT version()", &[])
            .await
            .map(|r| r.get::<_, String>(0))
            .map_err(map_pg_err)?;

        let current_db: String = client_state
            .client
            .query_one("SELECT current_database()", &[])
            .await
            .map(|r| r.get::<_, String>(0))
            .unwrap_or_else(|_| initial_db.to_string());

        Ok(Self {
            server_version: version,
            read_only: config.read_only,
            base_config: config.clone(),
            secrets: secrets.clone(),
            connect_host,
            connect_port,
            state: RwLock::new(Some(client_state)),
            active_db: RwLock::new(Some(current_db)),
            auto_commit: AtomicBool::new(true),
            in_transaction: AtomicBool::new(false),
            tunnel: Mutex::new(tunnel),
        })
    }

    async fn get_client(&self) -> CoreResult<(Arc<Client>, CancelToken, bool)> {
        let guard = self.state.read().await;
        let st = guard.as_ref().ok_or_else(|| {
            CoreError::ConnectionFailed("PostgreSQL session is closed".to_string())
        })?;
        Ok((Arc::clone(&st.client), st.cancel_token.clone(), st.tls_active))
    }
}

#[async_trait]
impl DatabaseSession for PostgresSession {
    fn engine(&self) -> EngineKind {
        EngineKind::PostgreSql
    }

    fn server_version(&self) -> &str {
        &self.server_version
    }

    async fn ping(&self) -> CoreResult<()> {
        let (client, _, _) = self.get_client().await?;
        client
            .simple_query("SELECT 1")
            .await
            .map(|_| ())
            .map_err(map_pg_err)
    }

    async fn close(&self) -> CoreResult<()> {
        if let Some(st) = self.state.write().await.take() {
            st.conn_task.abort();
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
        // PostgreSQL binds each connection to a single database, so switching
        // databases opens a fresh connection over the existing SSH tunnel.
        let new_state = open_pg_client(
            &self.base_config,
            &self.secrets,
            &self.connect_host,
            self.connect_port,
            database,
        )
        .await?;

        if let Some(old) = self.state.write().await.replace(new_state) {
            old.conn_task.abort();
        }
        self.in_transaction.store(false, Ordering::SeqCst);
        *self.active_db.write().await = Some(database.to_string());
        Ok(())
    }

    async fn list_databases(&self) -> CoreResult<Vec<DatabaseInfo>> {
        let (client, _, _) = self.get_client().await?;
        let sql = "SELECT d.datname, \
                          pg_encoding_to_char(d.encoding), \
                          d.datcollate, \
                          pg_get_userbyid(d.datdba), \
                          pg_database_size(d.oid) \
                   FROM pg_database d \
                   WHERE d.datistemplate = false \
                   ORDER BY d.datname";
        let rows = client.query(sql, &[]).await.map_err(map_pg_err)?;
        Ok(rows
            .into_iter()
            .map(|row| DatabaseInfo {
                name: row.get(0),
                charset: row.try_get(1).ok(),
                collation: row.try_get(2).ok(),
                owner: row.try_get(3).ok(),
                size_bytes: row.try_get::<_, i64>(4).ok().and_then(|v| u64::try_from(v).ok()),
            })
            .collect())
    }

    async fn list_schemas(&self, _database: &str) -> CoreResult<Vec<String>> {
        let (client, _, _) = self.get_client().await?;
        let sql = "SELECT nspname \
                   FROM pg_namespace \
                   WHERE nspname NOT LIKE 'pg_temp_%' \
                     AND nspname NOT LIKE 'pg_toast_temp_%' \
                   ORDER BY nspname";
        let rows = client.query(sql, &[]).await.map_err(map_pg_err)?;
        Ok(rows.into_iter().map(|r| r.get(0)).collect())
    }

    async fn list_tables(&self, schema: &str) -> CoreResult<Vec<TableInfo>> {
        let (client, _, _) = self.get_client().await?;
        let sql = "SELECT n.nspname, \
                          c.relname, \
                          COALESCE(s.n_live_tup, GREATEST(c.reltuples::bigint, 0)) AS row_est, \
                          pg_table_size(c.oid) AS data_len, \
                          pg_indexes_size(c.oid) AS idx_len, \
                          obj_description(c.oid, 'pg_class') AS comment \
                   FROM pg_class c \
                   JOIN pg_namespace n ON n.oid = c.relnamespace \
                   LEFT JOIN pg_stat_user_tables s ON s.relid = c.oid \
                   WHERE n.nspname = $1 AND c.relkind IN ('r', 'p') \
                   ORDER BY c.relname";
        let rows = client.query(sql, &[&schema]).await.map_err(map_pg_err)?;
        Ok(rows
            .into_iter()
            .map(|row| TableInfo {
                schema: row.get(0),
                name: row.get(1),
                engine: None,
                auto_increment: None,
                row_estimate: row.try_get::<_, i64>(2).ok().and_then(|v| u64::try_from(v).ok()),
                data_length: row.try_get::<_, i64>(3).ok().and_then(|v| u64::try_from(v).ok()),
                index_length: row.try_get::<_, i64>(4).ok().and_then(|v| u64::try_from(v).ok()),
                collation: None,
                comment: row.try_get::<_, Option<String>>(5).ok().flatten(),
            })
            .collect())
    }

    async fn list_views(&self, schema: &str) -> CoreResult<Vec<ViewInfo>> {
        let (client, _, _) = self.get_client().await?;
        let sql = "SELECT schemaname, viewname, definition, false AS is_mat \
                   FROM pg_views \
                   WHERE schemaname = $1 \
                   UNION ALL \
                   SELECT schemaname, matviewname, definition, true AS is_mat \
                   FROM pg_matviews \
                   WHERE schemaname = $1 \
                   ORDER BY 2";
        let rows = client.query(sql, &[&schema]).await.map_err(map_pg_err)?;
        Ok(rows
            .into_iter()
            .map(|row| ViewInfo {
                schema: row.get(0),
                name: row.get(1),
                definition: row.try_get::<_, Option<String>>(2).ok().flatten(),
                is_materialized: row.get(3),
            })
            .collect())
    }

    async fn list_columns(&self, schema: &str, table: &str) -> CoreResult<Vec<ColumnDefinition>> {
        let (client, _, _) = self.get_client().await?;
        let sql = "SELECT a.attname, \
                          pg_catalog.format_type(a.atttypid, a.atttypmod) AS data_type, \
                          NOT a.attnotnull AS is_nullable, \
                          pg_catalog.pg_get_expr(ad.adbin, ad.adrelid) AS default_val, \
                          EXISTS ( \
                              SELECT 1 FROM pg_index i \
                              WHERE i.indrelid = c.oid AND i.indisprimary \
                                AND a.attnum = ANY(i.indkey) \
                          ) AS is_pk, \
                          a.attidentity::text AS identity_kind, \
                          col_description(c.oid, a.attnum) AS comment, \
                          a.attnum::int4 AS ordinal_pos \
                   FROM pg_attribute a \
                   JOIN pg_class c ON c.oid = a.attrelid \
                   JOIN pg_namespace n ON n.oid = c.relnamespace \
                   LEFT JOIN pg_attrdef ad ON ad.adrelid = a.attrelid AND ad.adnum = a.attnum \
                   WHERE n.nspname = $1 AND c.relname = $2 \
                     AND a.attnum > 0 AND NOT a.attisdropped \
                   ORDER BY a.attnum";
        let rows = client
            .query(sql, &[&schema, &table])
            .await
            .map_err(map_pg_err)?;
        Ok(rows
            .into_iter()
            .map(|row| {
                let default_value: Option<String> = row.try_get(3).ok().flatten();
                let identity_kind: Option<String> = row.try_get(5).ok().flatten();
                let is_auto_increment = identity_kind
                    .as_deref()
                    .is_some_and(|k| k == "a" || k == "d")
                    || default_value
                        .as_deref()
                        .is_some_and(|d| d.starts_with("nextval("));
                let extra = match identity_kind.as_deref() {
                    Some("a") => Some("GENERATED ALWAYS AS IDENTITY".to_string()),
                    Some("d") => Some("GENERATED BY DEFAULT AS IDENTITY".to_string()),
                    _ => None,
                };
                ColumnDefinition {
                    name: row.get(0),
                    data_type: row.get(1),
                    nullable: row.get(2),
                    default_value,
                    is_primary_key: row.get(4),
                    is_auto_increment,
                    extra,
                    comment: row.try_get::<_, Option<String>>(6).ok().flatten(),
                    ordinal_position: row.try_get::<_, i32>(7).unwrap_or(0).max(0) as u32,
                }
            })
            .collect())
    }

    async fn list_indexes(&self, schema: &str, table: &str) -> CoreResult<Vec<IndexInfo>> {
        let (client, _, _) = self.get_client().await?;
        let sql = "SELECT idx.relname AS index_name, \
                          tbl.relname AS table_name, \
                          ARRAY( \
                              SELECT a.attname \
                              FROM unnest(i.indkey) WITH ORDINALITY AS k(attnum, ord) \
                              JOIN pg_attribute a ON a.attrelid = tbl.oid AND a.attnum = k.attnum \
                              ORDER BY k.ord \
                          ) AS cols, \
                          i.indisunique, \
                          i.indisprimary, \
                          am.amname AS index_type, \
                          obj_description(idx.oid, 'pg_class') AS comment \
                   FROM pg_index i \
                   JOIN pg_class idx ON idx.oid = i.indexrelid \
                   JOIN pg_class tbl ON tbl.oid = i.indrelid \
                   JOIN pg_namespace n ON n.oid = tbl.relnamespace \
                   JOIN pg_am am ON am.oid = idx.relam \
                   WHERE n.nspname = $1 AND tbl.relname = $2 \
                   ORDER BY idx.relname";
        let rows = client
            .query(sql, &[&schema, &table])
            .await
            .map_err(map_pg_err)?;
        Ok(rows
            .into_iter()
            .map(|row| IndexInfo {
                name: row.get(0),
                table_name: row.get(1),
                columns: row.try_get::<_, Vec<String>>(2).unwrap_or_default(),
                is_unique: row.get(3),
                is_primary: row.get(4),
                index_type: row.try_get::<_, Option<String>>(5).ok().flatten(),
                comment: row.try_get::<_, Option<String>>(6).ok().flatten(),
            })
            .collect())
    }

    async fn list_database_indexes(&self, schema: &str) -> CoreResult<Vec<IndexInfo>> {
        let (client, _, _) = self.get_client().await?;
        let sql = "SELECT idx.relname AS index_name, \
                          tbl.relname AS table_name, \
                          ARRAY( \
                              SELECT a.attname \
                              FROM unnest(i.indkey) WITH ORDINALITY AS k(attnum, ord) \
                              JOIN pg_attribute a ON a.attrelid = tbl.oid AND a.attnum = k.attnum \
                              ORDER BY k.ord \
                          ) AS cols, \
                          i.indisunique, \
                          i.indisprimary, \
                          am.amname AS index_type, \
                          obj_description(idx.oid, 'pg_class') AS comment \
                   FROM pg_index i \
                   JOIN pg_class idx ON idx.oid = i.indexrelid \
                   JOIN pg_class tbl ON tbl.oid = i.indrelid \
                   JOIN pg_namespace n ON n.oid = tbl.relnamespace \
                   JOIN pg_am am ON am.oid = idx.relam \
                   WHERE n.nspname = $1 \
                   ORDER BY tbl.relname, idx.relname";
        let rows = client.query(sql, &[&schema]).await.map_err(map_pg_err)?;
        Ok(rows
            .into_iter()
            .map(|row| IndexInfo {
                name: row.get(0),
                table_name: row.get(1),
                columns: row.try_get::<_, Vec<String>>(2).unwrap_or_default(),
                is_unique: row.get(3),
                is_primary: row.get(4),
                index_type: row.try_get::<_, Option<String>>(5).ok().flatten(),
                comment: row.try_get::<_, Option<String>>(6).ok().flatten(),
            })
            .collect())
    }

    async fn list_check_constraints(
        &self,
        schema: &str,
        table: &str,
    ) -> CoreResult<Vec<CheckConstraintInfo>> {
        let (client, _, _) = self.get_client().await?;
        let sql = "SELECT con.conname, tbl.relname, pg_get_constraintdef(con.oid) \
                   FROM pg_constraint con \
                   JOIN pg_class tbl ON tbl.oid = con.conrelid \
                   JOIN pg_namespace n ON n.oid = tbl.relnamespace \
                   WHERE con.contype = 'c' AND n.nspname = $1 AND tbl.relname = $2 \
                   ORDER BY con.conname";
        let rows = client
            .query(sql, &[&schema, &table])
            .await
            .map_err(map_pg_err)?;
        Ok(rows
            .into_iter()
            .map(|row| CheckConstraintInfo {
                name: row.get(0),
                table_name: row.get(1),
                expression: row.get(2),
            })
            .collect())
    }

    async fn database_ddl(&self, schema: &str) -> CoreResult<String> {
        let (client, _, _) = self.get_client().await?;
        let quoted = EngineKind::PostgreSql.quote_ident(schema);
        let row = client
            .query_opt(
                "SELECT pg_get_userbyid(nspowner), obj_description(oid, 'pg_namespace') \
                 FROM pg_namespace WHERE nspname = $1",
                &[&schema],
            )
            .await
            .map_err(map_pg_err)?;
        if let Some(row) = row {
            let owner: Option<String> = row.try_get(0).ok();
            let comment: Option<String> = row.try_get(1).ok().flatten();
            let mut ddl = match owner {
                Some(o) => format!(
                    "CREATE SCHEMA {quoted} AUTHORIZATION {};",
                    EngineKind::PostgreSql.quote_ident(&o)
                ),
                None => format!("CREATE SCHEMA {quoted};"),
            };
            if let Some(c) = comment.filter(|s| !s.is_empty()) {
                ddl.push_str(&format!(
                    "\nCOMMENT ON SCHEMA {quoted} IS '{}';",
                    c.replace('\'', "''")
                ));
            }
            return Ok(ddl);
        }
        Ok(format!("CREATE SCHEMA {quoted};"))
    }

    async fn list_foreign_keys(
        &self,
        schema: &str,
        table: &str,
    ) -> CoreResult<Vec<ForeignKeyInfo>> {
        let (client, _, _) = self.get_client().await?;
        let sql = "SELECT con.conname, \
                          tbl.relname, \
                          ARRAY( \
                              SELECT a.attname \
                              FROM unnest(con.conkey) WITH ORDINALITY AS k(attnum, ord) \
                              JOIN pg_attribute a ON a.attrelid = con.conrelid AND a.attnum = k.attnum \
                              ORDER BY k.ord \
                          ) AS cols, \
                          rn.nspname AS ref_schema, \
                          rtbl.relname AS ref_table, \
                          ARRAY( \
                              SELECT a.attname \
                              FROM unnest(con.confkey) WITH ORDINALITY AS k(attnum, ord) \
                              JOIN pg_attribute a ON a.attrelid = con.confrelid AND a.attnum = k.attnum \
                              ORDER BY k.ord \
                          ) AS ref_cols, \
                          con.confupdtype::text, \
                          con.confdeltype::text \
                   FROM pg_constraint con \
                   JOIN pg_class tbl ON tbl.oid = con.conrelid \
                   JOIN pg_namespace n ON n.oid = tbl.relnamespace \
                   JOIN pg_class rtbl ON rtbl.oid = con.confrelid \
                   JOIN pg_namespace rn ON rn.oid = rtbl.relnamespace \
                   WHERE con.contype = 'f' AND n.nspname = $1 AND tbl.relname = $2 \
                   ORDER BY con.conname";
        let rows = client
            .query(sql, &[&schema, &table])
            .await
            .map_err(map_pg_err)?;
        Ok(rows
            .into_iter()
            .map(|row| ForeignKeyInfo {
                name: row.get(0),
                table_name: row.get(1),
                columns: row.try_get::<_, Vec<String>>(2).unwrap_or_default(),
                referenced_schema: row.try_get::<_, Option<String>>(3).ok().flatten(),
                referenced_table: row.get(4),
                referenced_columns: row.try_get::<_, Vec<String>>(5).unwrap_or_default(),
                on_update: row
                    .try_get::<_, Option<String>>(6)
                    .ok()
                    .flatten()
                    .map(|c| pg_fk_action_name(&c).to_string()),
                on_delete: row
                    .try_get::<_, Option<String>>(7)
                    .ok()
                    .flatten()
                    .map(|c| pg_fk_action_name(&c).to_string()),
            })
            .collect())
    }

    async fn list_triggers(
        &self,
        schema: &str,
        table: Option<&str>,
    ) -> CoreResult<Vec<TriggerInfo>> {
        let (client, _, _) = self.get_client().await?;
        let rows = if let Some(tbl) = table {
            let sql = "SELECT t.tgname, \
                              c.relname, \
                              CASE \
                                  WHEN (t.tgtype::int & 2) <> 0 THEN 'BEFORE' \
                                  WHEN (t.tgtype::int & 64) <> 0 THEN 'INSTEAD OF' \
                                  ELSE 'AFTER' \
                              END AS timing, \
                              concat_ws(' OR ', \
                                  CASE WHEN (t.tgtype::int & 4) <> 0 THEN 'INSERT' END, \
                                  CASE WHEN (t.tgtype::int & 8) <> 0 THEN 'DELETE' END, \
                                  CASE WHEN (t.tgtype::int & 16) <> 0 THEN 'UPDATE' END, \
                                  CASE WHEN (t.tgtype::int & 32) <> 0 THEN 'TRUNCATE' END \
                              ) AS event, \
                              pg_get_triggerdef(t.oid) AS def \
                       FROM pg_trigger t \
                       JOIN pg_class c ON c.oid = t.tgrelid \
                       JOIN pg_namespace n ON n.oid = c.relnamespace \
                       WHERE NOT t.tgisinternal AND n.nspname = $1 AND c.relname = $2 \
                       ORDER BY t.tgname";
            client
                .query(sql, &[&schema, &tbl])
                .await
                .map_err(map_pg_err)?
        } else {
            let sql = "SELECT t.tgname, \
                              c.relname, \
                              CASE \
                                  WHEN (t.tgtype::int & 2) <> 0 THEN 'BEFORE' \
                                  WHEN (t.tgtype::int & 64) <> 0 THEN 'INSTEAD OF' \
                                  ELSE 'AFTER' \
                              END AS timing, \
                              concat_ws(' OR ', \
                                  CASE WHEN (t.tgtype::int & 4) <> 0 THEN 'INSERT' END, \
                                  CASE WHEN (t.tgtype::int & 8) <> 0 THEN 'DELETE' END, \
                                  CASE WHEN (t.tgtype::int & 16) <> 0 THEN 'UPDATE' END, \
                                  CASE WHEN (t.tgtype::int & 32) <> 0 THEN 'TRUNCATE' END \
                              ) AS event, \
                              pg_get_triggerdef(t.oid) AS def \
                       FROM pg_trigger t \
                       JOIN pg_class c ON c.oid = t.tgrelid \
                       JOIN pg_namespace n ON n.oid = c.relnamespace \
                       WHERE NOT t.tgisinternal AND n.nspname = $1 \
                       ORDER BY c.relname, t.tgname";
            client.query(sql, &[&schema]).await.map_err(map_pg_err)?
        };

        Ok(rows
            .into_iter()
            .map(|row| TriggerInfo {
                name: row.get(0),
                table_name: row.get(1),
                timing: row.get(2),
                event: row.get(3),
                definition: row.try_get::<_, Option<String>>(4).ok().flatten(),
            })
            .collect())
    }

    async fn list_routines(&self, schema: &str) -> CoreResult<Vec<RoutineInfo>> {
        let (client, _, _) = self.get_client().await?;
        let sql = "SELECT n.nspname, \
                          p.proname, \
                          p.prokind::text, \
                          pg_catalog.format_type(p.prorettype, NULL) AS ret_type, \
                          p.prosrc \
                   FROM pg_proc p \
                   JOIN pg_namespace n ON n.oid = p.pronamespace \
                   WHERE n.nspname = $1 AND p.prokind IN ('f', 'p') \
                   ORDER BY p.proname";
        let rows = client.query(sql, &[&schema]).await.map_err(map_pg_err)?;
        Ok(rows
            .into_iter()
            .map(|row| {
                let kind_str: String = row.get(2);
                let kind = if kind_str == "p" {
                    RoutineKind::Procedure
                } else {
                    RoutineKind::Function
                };
                RoutineInfo {
                    schema: row.get(0),
                    name: row.get(1),
                    kind,
                    return_type: row.try_get::<_, Option<String>>(3).ok().flatten(),
                    definition: row.try_get::<_, Option<String>>(4).ok().flatten(),
                }
            })
            .collect())
    }

    async fn list_sequences(&self, schema: &str) -> CoreResult<Vec<SequenceInfo>> {
        let (client, _, _) = self.get_client().await?;
        let sql = "SELECT schemaname, sequencename, start_value, increment_by, \
                          min_value, max_value, last_value \
                   FROM pg_sequences \
                   WHERE schemaname = $1 \
                   ORDER BY sequencename";
        let rows = client.query(sql, &[&schema]).await.map_err(map_pg_err)?;
        Ok(rows
            .into_iter()
            .map(|row| SequenceInfo {
                schema: row.get(0),
                name: row.get(1),
                start_value: row.try_get(2).ok().flatten(),
                increment_by: row.try_get(3).ok().flatten(),
                min_value: row.try_get(4).ok().flatten(),
                max_value: row.try_get(5).ok().flatten(),
                current_value: row.try_get(6).ok().flatten(),
            })
            .collect())
    }

    async fn list_events(&self, _database: &str) -> CoreResult<Vec<EventInfo>> {
        // PostgreSQL does not have built-in scheduled events like MySQL/MariaDB.
        Ok(Vec::new())
    }

    async fn table_ddl(&self, schema: &str, table: &str) -> CoreResult<String> {
        let columns = self.list_columns(schema, table).await?;
        let indexes = self.list_indexes(schema, table).await?;
        let foreign_keys = self.list_foreign_keys(schema, table).await?;
        Ok(reconstruct_create_table_ddl(
            Some(schema),
            table,
            &columns,
            &indexes,
            &foreign_keys,
        ))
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

        let (client, cancel_token, tls_active) = self.get_client().await?;
        let tls_mode = self.base_config.tls_mode;

        // If manual transaction mode is active and no transaction has started yet, start one.
        if !self.auto_commit.load(Ordering::SeqCst)
            && !self.in_transaction.swap(true, Ordering::SeqCst)
        {
            client
                .batch_execute("BEGIN")
                .await
                .map_err(map_pg_err)?;
        }

        // Spawn a cancellation watcher that triggers PostgreSQL's server-side CancelToken.
        let done_signal = CancellationToken::new();
        let cancel_watcher = {
            let cancel_clone = cancel.clone();
            let done_clone = done_signal.clone();
            tokio::spawn(async move {
                tokio::select! {
                    _ = done_clone.cancelled() => {}
                    _ = cancel_clone.cancelled() => {
                        if tls_active {
                            if let Ok(connector) = build_rustls_connector(tls_mode) {
                                let _ = cancel_token.cancel_query(connector).await;
                            }
                        } else {
                            let _ = cancel_token.cancel_query(NoTls).await;
                        }
                    }
                }
            })
        };

        let result = async {
            let exec_start = Instant::now();
            let stmt = tokio::select! {
                _ = cancel.cancelled() => return Err(CoreError::Cancelled),
                res = client.prepare(&request.sql) => res.map_err(map_pg_err)?,
            };

            if stmt.columns().is_empty() {
                let affected = tokio::select! {
                    _ = cancel.cancelled() => return Err(CoreError::Cancelled),
                    res = client.execute(&stmt, &[]) => res.map_err(map_pg_err)?,
                };
                let execution_time_ms = exec_start.elapsed().as_millis() as u64;
                return Ok(ResultBatch::from_affected_rows(affected, execution_time_ms));
            }

            // Resolve original column name, source table, schema, nullable, and PK flag
            // from pg_attribute + pg_index for any columns referencing a real table OID.
            let origin_map = resolve_column_origins(&client, stmt.columns()).await;

            let col_types: Vec<_> = stmt.columns().iter().map(|c| c.type_().clone()).collect();
            let col_metas: Vec<ColumnMeta> = stmt
                .columns()
                .iter()
                .map(|c| {
                    let (data_type, raw_type_name) = map_pg_type(c.type_());
                    let origin = c
                        .table_oid()
                        .zip(c.column_id())
                        .and_then(|key| origin_map.get(&key));

                    ColumnMeta {
                        name: CompactString::from(c.name()),
                        original_name: origin.map(|o| o.column_name.clone()),
                        source_table: origin.map(|o| o.table_name.clone()),
                        source_schema: origin.map(|o| o.schema_name.clone()),
                        data_type,
                        raw_type_name,
                        is_primary_key: origin.is_some_and(|o| o.is_primary_key),
                        nullable: origin.map_or(true, |o| o.nullable),
                    }
                })
                .collect();

            let row_stream = tokio::select! {
                _ = cancel.cancelled() => return Err(CoreError::Cancelled),
                res = client.query_raw(&stmt, std::iter::empty::<&(dyn ToSql + Sync)>()) => {
                    res.map_err(map_pg_err)?
                }
            };
            let execution_time_ms = exec_start.elapsed().as_millis() as u64;

            let fetch_start = Instant::now();
            let limit = request.fetch_limit;
            let skip_offset = request.offset.unwrap_or(0);
            let mut batch = ResultBatch::new(col_metas, limit.min(1024));
            let mut skipped = 0u64;
            let mut fetched = 0usize;
            let mut has_more = false;

            pin_mut!(row_stream);
            while let Some(row) = tokio::select! {
                _ = cancel.cancelled() => return Err(CoreError::Cancelled),
                next = row_stream.try_next() => next.map_err(map_pg_err)?,
            } {
                if skipped < skip_offset {
                    skipped += 1;
                    continue;
                }
                if fetched >= limit {
                    has_more = true;
                    break;
                }
                let mut cells = Vec::with_capacity(col_types.len());
                for (idx, pg_type) in col_types.iter().enumerate() {
                    cells.push(decode_pg_cell(&row, idx, pg_type));
                }
                batch.push_row(cells)?;
                fetched += 1;
            }

            batch.has_more = has_more;
            batch.execution_time_ms = execution_time_ms;
            batch.fetch_time_ms = fetch_start.elapsed().as_millis() as u64;
            Ok(batch)
        }
        .await;

        done_signal.cancel();
        cancel_watcher.abort();
        result
    }

    async fn set_auto_commit(&self, enabled: bool) -> CoreResult<()> {
        self.auto_commit.store(enabled, Ordering::SeqCst);
        if enabled && self.in_transaction.swap(false, Ordering::SeqCst) {
            let (client, _, _) = self.get_client().await?;
            client.batch_execute("COMMIT").await.map_err(map_pg_err)?;
        }
        Ok(())
    }

    async fn commit(&self) -> CoreResult<()> {
        let (client, _, _) = self.get_client().await?;
        client.batch_execute("COMMIT").await.map_err(map_pg_err)?;
        self.in_transaction.store(false, Ordering::SeqCst);
        Ok(())
    }

    async fn rollback(&self) -> CoreResult<()> {
        let (client, _, _) = self.get_client().await?;
        client.batch_execute("ROLLBACK").await.map_err(map_pg_err)?;
        self.in_transaction.store(false, Ordering::SeqCst);
        Ok(())
    }
}

struct ColumnOrigin {
    schema_name: CompactString,
    table_name: CompactString,
    column_name: CompactString,
    is_primary_key: bool,
    nullable: bool,
}

async fn resolve_column_origins(
    client: &Client,
    columns: &[tokio_postgres::Column],
) -> HashMap<(u32, i16), ColumnOrigin> {
    let table_oids: Vec<u32> = columns
        .iter()
        .filter_map(|c| c.table_oid())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();

    if table_oids.is_empty() {
        return HashMap::new();
    }

    let sql = "SELECT c.oid, \
                      a.attnum, \
                      n.nspname, \
                      c.relname, \
                      a.attname, \
                      NOT a.attnotnull AS is_nullable, \
                      EXISTS ( \
                          SELECT 1 FROM pg_index i \
                          WHERE i.indrelid = c.oid AND i.indisprimary \
                            AND a.attnum = ANY(i.indkey) \
                      ) AS is_pk \
               FROM pg_attribute a \
               JOIN pg_class c ON c.oid = a.attrelid \
               JOIN pg_namespace n ON n.oid = c.relnamespace \
               WHERE c.oid = ANY($1) AND a.attnum > 0 AND NOT a.attisdropped";

    let Ok(rows) = client.query(sql, &[&table_oids]).await else {
        return HashMap::new();
    };

    let mut map = HashMap::with_capacity(rows.len());
    for row in rows {
        let oid: u32 = row.get(0);
        let attnum: i16 = row.get(1);
        let schema_name: String = row.get(2);
        let table_name: String = row.get(3);
        let column_name: String = row.get(4);
        let nullable: bool = row.get(5);
        let is_primary_key: bool = row.get(6);
        map.insert(
            (oid, attnum),
            ColumnOrigin {
                schema_name: CompactString::from(schema_name),
                table_name: CompactString::from(table_name),
                column_name: CompactString::from(column_name),
                is_primary_key,
                nullable,
            },
        );
    }
    map
}

fn pg_fk_action_name(code: &str) -> &'static str {
    match code {
        "a" => "NO ACTION",
        "r" => "RESTRICT",
        "c" => "CASCADE",
        "n" => "SET NULL",
        "d" => "SET DEFAULT",
        _ => "NO ACTION",
    }
}

fn build_pg_config(
    config: &ConnectionConfig,
    secrets: &ConnectionSecrets,
    host: &str,
    port: u16,
    database: &str,
) -> Config {
    let mut pg_cfg = Config::new();
    pg_cfg
        .host(host)
        .port(port)
        .user(&config.username)
        .dbname(database)
        .application_name("RBeaver");
    if let Some(pw) = secrets.db_password.as_deref() {
        pg_cfg.password(pw);
    }
    pg_cfg
}

async fn open_pg_client(
    config: &ConnectionConfig,
    secrets: &ConnectionSecrets,
    host: &str,
    port: u16,
    database: &str,
) -> CoreResult<PgClientState> {
    let pg_cfg = build_pg_config(config, secrets, host, port, database);

    match config.tls_mode {
        TlsMode::Disable => connect_no_tls(&pg_cfg).await,
        TlsMode::Prefer => {
            let connector = build_rustls_connector(TlsMode::Prefer)?;
            match pg_cfg.connect(connector).await {
                Ok((client, connection)) => {
                    let cancel_token = client.cancel_token();
                    let conn_task = tokio::spawn(async move {
                        if let Err(err) = connection.await {
                            tracing::debug!("PostgreSQL TLS connection terminated: {err}");
                        }
                    });
                    Ok(PgClientState {
                        client: Arc::new(client),
                        cancel_token,
                        tls_active: true,
                        conn_task,
                    })
                }
                Err(tls_err) => {
                    tracing::debug!(
                        "PostgreSQL TLS preferred handshake failed ({tls_err}); falling back to NoTls"
                    );
                    connect_no_tls(&pg_cfg).await
                }
            }
        }
        TlsMode::Require | TlsMode::VerifyCa | TlsMode::VerifyFull => {
            let connector = build_rustls_connector(config.tls_mode)?;
            let (client, connection) = pg_cfg
                .connect(connector)
                .await
                .map_err(map_pg_connect_err)?;
            let cancel_token = client.cancel_token();
            let conn_task = tokio::spawn(async move {
                if let Err(err) = connection.await {
                    tracing::debug!("PostgreSQL TLS connection terminated: {err}");
                }
            });
            Ok(PgClientState {
                client: Arc::new(client),
                cancel_token,
                tls_active: true,
                conn_task,
            })
        }
    }
}

async fn connect_no_tls(pg_cfg: &Config) -> CoreResult<PgClientState> {
    let (client, connection) = pg_cfg.connect(NoTls).await.map_err(map_pg_connect_err)?;
    let cancel_token = client.cancel_token();
    let conn_task = tokio::spawn(async move {
        if let Err(err) = connection.await {
            tracing::debug!("PostgreSQL plaintext connection terminated: {err}");
        }
    });
    Ok(PgClientState {
        client: Arc::new(client),
        cancel_token,
        tls_active: false,
        conn_task,
    })
}

fn map_pg_connect_err(err: tokio_postgres::Error) -> CoreError {
    if let Some(db_err) = err.as_db_error() {
        let code = db_err.code().code();
        if code == "28P01" || code == "28000" {
            return CoreError::AuthenticationFailed(db_err.message().to_string());
        }
    }
    CoreError::ConnectionFailed(err.to_string())
}

fn map_pg_err(err: tokio_postgres::Error) -> CoreError {
    if let Some(db_err) = err.as_db_error() {
        let code = db_err.code().code();
        if code == "57014" {
            // query_canceled
            return CoreError::Cancelled;
        }
        return CoreError::QueryFailed {
            message: db_err.message().to_string(),
            code: Some(code.to_string()),
            sql_state: Some(code.to_string()),
        };
    }
    CoreError::QueryFailed {
        message: err.to_string(),
        code: None,
        sql_state: None,
    }
}
