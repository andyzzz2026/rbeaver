use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use compact_str::CompactString;
use futures::{TryStreamExt, pin_mut};
use rbeaver_core::{
    CheckConstraintInfo, ColumnDefinition, ColumnMeta, ConnectionConfig, ConnectionSecrets,
    CoreError, CoreResult, DatabaseDriver, DatabaseInfo, DatabaseSession, EngineKind, EventInfo,
    ForeignKeyInfo, IndexInfo, QueryRequest, ResultBatch, RoutineInfo, RoutineKind, SequenceInfo,
    SshTunnel, TableInfo, TlsMode, TriggerInfo, ViewInfo, apply_fetch_limit_if_unbounded,
    check_read_only, requires_pinned_session, transaction_boundary_transition,
};
use tokio::sync::{Mutex, OwnedSemaphorePermit, RwLock, Semaphore};
use tokio::task::JoinHandle;
use tokio_postgres::types::ToSql;
use tokio_postgres::{CancelToken, Client, Config, NoTls, Row};
use tokio_util::sync::CancellationToken;

use crate::ddl::reconstruct_create_table_ddl;
use crate::tls::build_rustls_connector;
use crate::types::{decode_pg_cell, map_pg_type};

const CONNECT_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(15);
const METADATA_OP_TIMEOUT: Duration = Duration::from_secs(30);
const POOL_IDLE_TTL: Duration = Duration::from_secs(60);
const TCP_KEEPALIVE_IDLE: Duration = Duration::from_secs(30);

const METADATA_POOL_MAX: usize = 3;
const QUERY_POOL_MAX: usize = 4;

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
    database: String,
    client: Arc<Client>,
    cancel_token: CancelToken,
    tls_active: bool,
    conn_task: JoinHandle<()>,
    last_used: Instant,
}

impl PgClientState {
    fn is_usable(&self) -> bool {
        !self.client.is_closed() && self.last_used.elapsed() < POOL_IDLE_TTL
    }

    fn abort(self) {
        self.conn_task.abort();
    }
}

/// Lightweight per-database bounded idle pool for PostgreSQL connections.
struct PgClientPool {
    max_conns: usize,
    permits: Arc<Semaphore>,
    idle: Arc<StdMutex<HashMap<String, VecDeque<PgClientState>>>>,
}

impl PgClientPool {
    fn new(max_conns: usize) -> Self {
        Self {
            max_conns,
            permits: Arc::new(Semaphore::new(max_conns)),
            idle: Arc::new(StdMutex::new(HashMap::new())),
        }
    }

    fn insert_idle(&self, mut state: PgClientState) {
        state.last_used = Instant::now();
        if let Ok(mut map) = self.idle.lock() {
            prune_idle_map(&mut map, self.max_conns.saturating_sub(1));
            map.entry(state.database.clone()).or_default().push_back(state);
        } else {
            state.abort();
        }
    }

    fn pop_idle(&self, database: &str) -> Option<PgClientState> {
        let mut map = self.idle.lock().ok()?;
        prune_expired_in_map(&mut map);
        let queue = map.get_mut(database)?;
        while let Some(st) = queue.pop_front() {
            if st.is_usable() {
                return Some(st);
            }
            st.abort();
        }
        None
    }

    fn close_all(&self) {
        if let Ok(mut map) = self.idle.lock() {
            for (_, mut q) in map.drain() {
                while let Some(st) = q.pop_front() {
                    st.abort();
                }
            }
        }
    }
}

struct PgPooledLease {
    _permit: OwnedSemaphorePermit,
    state: Option<PgClientState>,
    idle: Arc<StdMutex<HashMap<String, VecDeque<PgClientState>>>>,
    max_conns: usize,
}

impl PgPooledLease {
    fn state(&self) -> &PgClientState {
        self.state.as_ref().expect("lease state present")
    }

    fn discard(mut self) {
        if let Some(st) = self.state.take() {
            st.abort();
        }
    }
}

impl Drop for PgPooledLease {
    fn drop(&mut self) {
        if let Some(mut st) = self.state.take() {
            if st.client.is_closed() {
                st.abort();
            } else {
                st.last_used = Instant::now();
                if let Ok(mut map) = self.idle.lock() {
                    prune_idle_map(&mut map, self.max_conns.saturating_sub(1));
                    map.entry(st.database.clone()).or_default().push_back(st);
                } else {
                    st.abort();
                }
            }
        }
    }
}

fn prune_expired_in_map(map: &mut HashMap<String, VecDeque<PgClientState>>) {
    for queue in map.values_mut() {
        let mut kept = VecDeque::with_capacity(queue.len());
        while let Some(st) = queue.pop_front() {
            if st.is_usable() {
                kept.push_back(st);
            } else {
                st.abort();
            }
        }
        *queue = kept;
    }
    map.retain(|_, q| !q.is_empty());
}

fn prune_idle_map(map: &mut HashMap<String, VecDeque<PgClientState>>, max_kept: usize) {
    prune_expired_in_map(map);
    loop {
        let total: usize = map.values().map(VecDeque::len).sum();
        if total <= max_kept {
            break;
        }
        // Evict the oldest idle connection across all databases.
        let oldest_db = map
            .iter()
            .filter_map(|(db, q)| q.front().map(|st| (db.clone(), st.last_used)))
            .min_by_key(|(_, ts)| *ts)
            .map(|(db, _)| db);
        let Some(db) = oldest_db else {
            break;
        };
        if let Some(q) = map.get_mut(&db)
            && let Some(evicted) = q.pop_front()
        {
            evicted.abort();
        }
        map.retain(|_, q| !q.is_empty());
    }
}

enum PgExecOutcome {
    Clean(CoreResult<ResultBatch>),
    Dirty(CoreResult<ResultBatch>),
}

/// Active PostgreSQL connection session with 3-lane async connection isolation:
///
/// - `metadata_pool` (`max=3`, idle TTL `60s`): Navigator, Object Viewer, Table Properties, Autocomplete.
/// - `query_pool` (`max=4`, idle TTL `60s`): concurrent auto-commit Data Grid / Table Data / SQL queries.
/// - `tx_client` (`1` lazy pinned connection): Manual transaction mode, `execute_transaction`, `BEGIN..COMMIT`.
pub struct PostgresSession {
    server_version: String,
    read_only: bool,
    base_config: ConnectionConfig,
    secrets: ConnectionSecrets,
    connect_host: String,
    connect_port: u16,
    metadata_pool: PgClientPool,
    query_pool: PgClientPool,
    tx_client: Mutex<Option<PgClientState>>,
    active_db: RwLock<Option<String>>,
    auto_commit: AtomicBool,
    in_transaction: AtomicBool,
    tunnel: Mutex<Option<SshTunnel>>,
    tunnel_closed: Option<Arc<AtomicBool>>,
    session_cancel: CancellationToken,
    closed: AtomicBool,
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

        let tunnel_closed = tunnel.as_ref().map(SshTunnel::closed_flag);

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

        let version: String = match tokio::time::timeout(
            CONNECT_ACQUIRE_TIMEOUT,
            client_state.client.query_one("SELECT version()", &[]),
        )
        .await
        {
            Ok(Ok(r)) => r.get::<_, String>(0),
            Ok(Err(e)) => {
                client_state.abort();
                return Err(map_pg_err(e));
            }
            Err(_) => {
                client_state.abort();
                return Err(CoreError::ConnectionFailed(
                    "Timed out reading PostgreSQL server version".to_string(),
                ));
            }
        };

        let current_db: String = match tokio::time::timeout(
            CONNECT_ACQUIRE_TIMEOUT,
            client_state
                .client
                .query_one("SELECT current_database()", &[]),
        )
        .await
        {
            Ok(Ok(r)) => r.get::<_, String>(0),
            _ => initial_db.to_string(),
        };

        let metadata_pool = PgClientPool::new(METADATA_POOL_MAX);
        metadata_pool.insert_idle(client_state);

        Ok(Self {
            server_version: version,
            read_only: config.read_only,
            base_config: config.clone(),
            secrets: secrets.clone(),
            connect_host,
            connect_port,
            metadata_pool,
            query_pool: PgClientPool::new(QUERY_POOL_MAX),
            tx_client: Mutex::new(None),
            active_db: RwLock::new(Some(current_db)),
            auto_commit: AtomicBool::new(true),
            in_transaction: AtomicBool::new(false),
            tunnel: Mutex::new(tunnel),
            tunnel_closed,
            session_cancel: CancellationToken::new(),
            closed: AtomicBool::new(false),
        })
    }

    fn ensure_open(&self) -> CoreResult<()> {
        if self.is_closed() {
            Err(pg_closed_err())
        } else {
            Ok(())
        }
    }

    async fn resolve_target_db(&self, requested: Option<&str>) -> String {
        if let Some(db) = requested.filter(|s| !s.is_empty()) {
            return db.to_string();
        }
        if let Some(db) = self.active_db.read().await.clone() {
            return db;
        }
        self.base_config
            .default_database
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or("postgres")
            .to_string()
    }

    async fn acquire_from_pool(
        &self,
        pool: &PgClientPool,
        database: &str,
        cancel: Option<&CancellationToken>,
    ) -> CoreResult<PgPooledLease> {
        self.ensure_open()?;
        let permit_fut = pool.permits.clone().acquire_owned();
        let permit_res = match cancel {
            Some(tok) => {
                tokio::select! {
                    _ = self.session_cancel.cancelled() => return Err(pg_closed_err()),
                    _ = tok.cancelled() => return Err(CoreError::Cancelled),
                    r = tokio::time::timeout(CONNECT_ACQUIRE_TIMEOUT, permit_fut) => r,
                }
            }
            None => {
                tokio::select! {
                    _ = self.session_cancel.cancelled() => return Err(pg_closed_err()),
                    r = tokio::time::timeout(CONNECT_ACQUIRE_TIMEOUT, permit_fut) => r,
                }
            }
        };

        let permit = match permit_res {
            Ok(Ok(p)) => p,
            Ok(Err(_)) => return Err(pg_closed_err()),
            Err(_) => {
                return Err(CoreError::ConnectionFailed(format!(
                    "Timed out after {}s waiting for an available PostgreSQL connection",
                    CONNECT_ACQUIRE_TIMEOUT.as_secs()
                )));
            }
        };

        let state = if let Some(idle_st) = pool.pop_idle(database) {
            idle_st
        } else {
            let connect_fut = open_pg_client(
                &self.base_config,
                &self.secrets,
                &self.connect_host,
                self.connect_port,
                database,
            );
            let st_res = match cancel {
                Some(tok) => {
                    tokio::select! {
                        _ = self.session_cancel.cancelled() => return Err(pg_closed_err()),
                        _ = tok.cancelled() => return Err(CoreError::Cancelled),
                        r = tokio::time::timeout(CONNECT_ACQUIRE_TIMEOUT, connect_fut) => r,
                    }
                }
                None => {
                    tokio::select! {
                        _ = self.session_cancel.cancelled() => return Err(pg_closed_err()),
                        r = tokio::time::timeout(CONNECT_ACQUIRE_TIMEOUT, connect_fut) => r,
                    }
                }
            };
            match st_res {
                Ok(Ok(st)) => st,
                Ok(Err(e)) => return Err(e),
                Err(_) => {
                    return Err(CoreError::ConnectionFailed(format!(
                        "PostgreSQL connection to '{}' timed out after {}s",
                        database,
                        CONNECT_ACQUIRE_TIMEOUT.as_secs()
                    )));
                }
            }
        };

        Ok(PgPooledLease {
            _permit: permit,
            state: Some(state),
            idle: Arc::clone(&pool.idle),
            max_conns: pool.max_conns,
        })
    }

    async fn metadata_query(
        &self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> CoreResult<Vec<Row>> {
        self.metadata_query_in_db(None, sql, params).await
    }

    async fn metadata_query_in_db(
        &self,
        database: Option<&str>,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> CoreResult<Vec<Row>> {
        let db = self.resolve_target_db(database).await;
        for attempt in 0..2 {
            let lease = self
                .acquire_from_pool(&self.metadata_pool, &db, None)
                .await?;
            let client = Arc::clone(&lease.state().client);
            let cancel_token = lease.state().cancel_token.clone();
            let tls_active = lease.state().tls_active;

            let op_res = tokio::select! {
                _ = self.session_cancel.cancelled() => {
                    trigger_pg_cancel(cancel_token, tls_active, self.base_config.tls_mode);
                    lease.discard();
                    return Err(pg_closed_err());
                }
                r = tokio::time::timeout(METADATA_OP_TIMEOUT, client.query(sql, params)) => r,
            };

            match op_res {
                Ok(Ok(rows)) => return Ok(rows),
                Ok(Err(err)) => {
                    let retryable = is_retryable_pg_err(&err);
                    if retryable || client.is_closed() {
                        lease.discard();
                        if retryable && attempt == 0 {
                            tracing::debug!(
                                "Retrying PostgreSQL metadata query after stale connection: {err}"
                            );
                            continue;
                        }
                    }
                    return Err(map_pg_err(err));
                }
                Err(_) => {
                    trigger_pg_cancel(cancel_token, tls_active, self.base_config.tls_mode);
                    lease.discard();
                    return Err(CoreError::QueryFailed {
                        message: format!(
                            "Metadata query timed out after {}s",
                            METADATA_OP_TIMEOUT.as_secs()
                        ),
                        code: None,
                        sql_state: None,
                    });
                }
            }
        }
        unreachable!("metadata_query retry loop always returns")
    }

    async fn list_tables_impl(
        &self,
        database: Option<&str>,
        schema: &str,
    ) -> CoreResult<Vec<TableInfo>> {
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
        let rows = self.metadata_query_in_db(database, sql, &[&schema]).await?;
        Ok(rows
            .into_iter()
            .map(|row| TableInfo {
                schema: row.get(0),
                name: row.get(1),
                engine: None,
                auto_increment: None,
                row_estimate: row
                    .try_get::<_, i64>(2)
                    .ok()
                    .and_then(|v| u64::try_from(v).ok()),
                data_length: row
                    .try_get::<_, i64>(3)
                    .ok()
                    .and_then(|v| u64::try_from(v).ok()),
                index_length: row
                    .try_get::<_, i64>(4)
                    .ok()
                    .and_then(|v| u64::try_from(v).ok()),
                collation: None,
                comment: row.try_get::<_, Option<String>>(5).ok().flatten(),
            })
            .collect())
    }

    async fn list_views_impl(
        &self,
        database: Option<&str>,
        schema: &str,
    ) -> CoreResult<Vec<ViewInfo>> {
        let sql = "SELECT schemaname, viewname, definition, false AS is_mat \
                   FROM pg_views \
                   WHERE schemaname = $1 \
                   UNION ALL \
                   SELECT schemaname, matviewname, definition, true AS is_mat \
                   FROM pg_matviews \
                   WHERE schemaname = $1 \
                   ORDER BY 2";
        let rows = self.metadata_query_in_db(database, sql, &[&schema]).await?;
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

    async fn list_triggers_impl(
        &self,
        database: Option<&str>,
        schema: &str,
        table: Option<&str>,
    ) -> CoreResult<Vec<TriggerInfo>> {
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
            self.metadata_query_in_db(database, sql, &[&schema, &tbl])
                .await?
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
            self.metadata_query_in_db(database, sql, &[&schema]).await?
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

    async fn list_routines_impl(
        &self,
        database: Option<&str>,
        schema: &str,
    ) -> CoreResult<Vec<RoutineInfo>> {
        let sql = "SELECT n.nspname, \
                          p.proname, \
                          p.prokind::text, \
                          pg_catalog.format_type(p.prorettype, NULL) AS ret_type, \
                          p.prosrc \
                   FROM pg_proc p \
                   JOIN pg_namespace n ON n.oid = p.pronamespace \
                   WHERE n.nspname = $1 AND p.prokind IN ('f', 'p') \
                   ORDER BY p.proname";
        let rows = self.metadata_query_in_db(database, sql, &[&schema]).await?;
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

    async fn list_sequences_impl(
        &self,
        database: Option<&str>,
        schema: &str,
    ) -> CoreResult<Vec<SequenceInfo>> {
        let sql = "SELECT schemaname, sequencename, start_value, increment_by, \
                          min_value, max_value, last_value \
                   FROM pg_sequences \
                   WHERE schemaname = $1 \
                   ORDER BY sequencename";
        let rows = self.metadata_query_in_db(database, sql, &[&schema]).await?;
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

    async fn list_columns_impl(
        &self,
        database: Option<&str>,
        schema: &str,
        table: &str,
    ) -> CoreResult<Vec<ColumnDefinition>> {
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
        let rows = self
            .metadata_query_in_db(database, sql, &[&schema, &table])
            .await?;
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

    async fn list_indexes_impl(
        &self,
        database: Option<&str>,
        schema: &str,
        table: &str,
    ) -> CoreResult<Vec<IndexInfo>> {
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
        let rows = self
            .metadata_query_in_db(database, sql, &[&schema, &table])
            .await?;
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

    async fn list_database_indexes_impl(
        &self,
        database: Option<&str>,
        schema: &str,
    ) -> CoreResult<Vec<IndexInfo>> {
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
        let rows = self.metadata_query_in_db(database, sql, &[&schema]).await?;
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

    async fn list_check_constraints_impl(
        &self,
        database: Option<&str>,
        schema: &str,
        table: &str,
    ) -> CoreResult<Vec<CheckConstraintInfo>> {
        let sql = "SELECT con.conname, tbl.relname, pg_get_constraintdef(con.oid) \
                   FROM pg_constraint con \
                   JOIN pg_class tbl ON tbl.oid = con.conrelid \
                   JOIN pg_namespace n ON n.oid = tbl.relnamespace \
                   WHERE con.contype = 'c' AND n.nspname = $1 AND tbl.relname = $2 \
                   ORDER BY con.conname";
        let rows = self
            .metadata_query_in_db(database, sql, &[&schema, &table])
            .await?;
        Ok(rows
            .into_iter()
            .map(|row| CheckConstraintInfo {
                name: row.get(0),
                table_name: row.get(1),
                expression: row.get(2),
            })
            .collect())
    }

    async fn database_ddl_impl(
        &self,
        database: Option<&str>,
        schema: &str,
    ) -> CoreResult<String> {
        let quoted = EngineKind::PostgreSql.quote_ident(schema);
        let row = self
            .metadata_query_opt_in_db(
                database,
                "SELECT pg_get_userbyid(nspowner), obj_description(oid, 'pg_namespace') \
                 FROM pg_namespace WHERE nspname = $1",
                &[&schema],
            )
            .await?;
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

    async fn list_foreign_keys_impl(
        &self,
        database: Option<&str>,
        schema: &str,
        table: &str,
    ) -> CoreResult<Vec<ForeignKeyInfo>> {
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
        let rows = self
            .metadata_query_in_db(database, sql, &[&schema, &table])
            .await?;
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

    async fn table_ddl_impl(
        &self,
        database: Option<&str>,
        schema: &str,
        table: &str,
    ) -> CoreResult<String> {
        let (columns, indexes, foreign_keys) = tokio::try_join!(
            self.list_columns_impl(database, schema, table),
            self.list_indexes_impl(database, schema, table),
            self.list_foreign_keys_impl(database, schema, table),
        )?;
        Ok(reconstruct_create_table_ddl(
            Some(schema),
            table,
            &columns,
            &indexes,
            &foreign_keys,
        ))
    }

    async fn metadata_query_opt_in_db(
        &self,
        database: Option<&str>,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> CoreResult<Option<Row>> {
        let db = self.resolve_target_db(database).await;
        for attempt in 0..2 {
            let lease = self
                .acquire_from_pool(&self.metadata_pool, &db, None)
                .await?;
            let client = Arc::clone(&lease.state().client);
            let cancel_token = lease.state().cancel_token.clone();
            let tls_active = lease.state().tls_active;

            let op_res = tokio::select! {
                _ = self.session_cancel.cancelled() => {
                    trigger_pg_cancel(cancel_token, tls_active, self.base_config.tls_mode);
                    lease.discard();
                    return Err(pg_closed_err());
                }
                r = tokio::time::timeout(METADATA_OP_TIMEOUT, client.query_opt(sql, params)) => r,
            };

            match op_res {
                Ok(Ok(row)) => return Ok(row),
                Ok(Err(err)) => {
                    let retryable = is_retryable_pg_err(&err);
                    if retryable || client.is_closed() {
                        lease.discard();
                        if retryable && attempt == 0 {
                            continue;
                        }
                    }
                    return Err(map_pg_err(err));
                }
                Err(_) => {
                    trigger_pg_cancel(cancel_token, tls_active, self.base_config.tls_mode);
                    lease.discard();
                    return Err(CoreError::QueryFailed {
                        message: format!(
                            "Metadata query timed out after {}s",
                            METADATA_OP_TIMEOUT.as_secs()
                        ),
                        code: None,
                        sql_state: None,
                    });
                }
            }
        }
        unreachable!("metadata_query_opt retry loop always returns")
    }

    async fn ensure_tx_client<'a>(
        &self,
        guard: &'a mut Option<PgClientState>,
        target_db: &str,
    ) -> CoreResult<&'a mut PgClientState> {
        self.ensure_open()?;
        let need_new = match guard.as_ref() {
            None => true,
            Some(st) => {
                st.client.is_closed()
                    || (!self.in_transaction.load(Ordering::SeqCst) && st.database != target_db)
            }
        };
        if need_new {
            if let Some(old) = guard.take() {
                old.abort();
            }
            let st = tokio::time::timeout(
                CONNECT_ACQUIRE_TIMEOUT,
                open_pg_client(
                    &self.base_config,
                    &self.secrets,
                    &self.connect_host,
                    self.connect_port,
                    target_db,
                ),
            )
            .await
            .map_err(|_| {
                CoreError::ConnectionFailed(format!(
                    "Timed out opening PostgreSQL transaction connection to '{target_db}'"
                ))
            })??;
            *guard = Some(st);
        }
        Ok(guard.as_mut().expect("tx_client initialized"))
    }

    async fn execute_query_on_state(
        &self,
        st: &PgClientState,
        request: &QueryRequest,
        cancel: &CancellationToken,
    ) -> PgExecOutcome {
        let client = Arc::clone(&st.client);
        let cancel_token = st.cancel_token.clone();
        let tls_active = st.tls_active;
        let tls_mode = self.base_config.tls_mode;

        let bounded = apply_fetch_limit_if_unbounded(
            &request.sql,
            EngineKind::PostgreSql,
            request.fetch_limit,
            request.offset,
        );

        let done_signal = CancellationToken::new();
        let cancel_watcher = {
            let cancel_clone = cancel.clone();
            let session_cancel_clone = self.session_cancel.clone();
            let done_clone = done_signal.clone();
            let ct = cancel_token.clone();
            tokio::spawn(async move {
                tokio::select! {
                    _ = done_clone.cancelled() => {}
                    _ = cancel_clone.cancelled() => {
                        send_pg_cancel(ct, tls_active, tls_mode).await;
                    }
                    _ = session_cancel_clone.cancelled() => {
                        send_pg_cancel(ct, tls_active, tls_mode).await;
                    }
                }
            })
        };

        let outcome = async {
            let exec_start = Instant::now();
            let stmt = tokio::select! {
                _ = self.session_cancel.cancelled() => return PgExecOutcome::Dirty(Err(pg_closed_err())),
                _ = cancel.cancelled() => return PgExecOutcome::Dirty(Err(CoreError::Cancelled)),
                res = client.prepare(&bounded.sql) => match res {
                    Ok(s) => s,
                    Err(err) => {
                        let dirty = is_retryable_pg_err(&err) || client.is_closed();
                        let mapped = Err(map_pg_err(err));
                        return if dirty {
                            PgExecOutcome::Dirty(mapped)
                        } else {
                            PgExecOutcome::Clean(mapped)
                        };
                    }
                },
            };

            if stmt.columns().is_empty() {
                let affected = tokio::select! {
                    _ = self.session_cancel.cancelled() => return PgExecOutcome::Dirty(Err(pg_closed_err())),
                    _ = cancel.cancelled() => return PgExecOutcome::Dirty(Err(CoreError::Cancelled)),
                    res = client.execute(&stmt, &[]) => match res {
                        Ok(n) => n,
                        Err(err) => {
                            let dirty = is_retryable_pg_err(&err) || client.is_closed();
                            let mapped = Err(map_pg_err(err));
                            return if dirty {
                                PgExecOutcome::Dirty(mapped)
                            } else {
                                PgExecOutcome::Clean(mapped)
                            };
                        }
                    },
                };
                let execution_time_ms = exec_start.elapsed().as_millis() as u64;
                return PgExecOutcome::Clean(Ok(ResultBatch::from_affected_rows(
                    affected,
                    execution_time_ms,
                )));
            }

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
                _ = self.session_cancel.cancelled() => return PgExecOutcome::Dirty(Err(pg_closed_err())),
                _ = cancel.cancelled() => return PgExecOutcome::Dirty(Err(CoreError::Cancelled)),
                res = client.query_raw(&stmt, std::iter::empty::<&(dyn ToSql + Sync)>()) => match res {
                    Ok(stream) => stream,
                    Err(err) => {
                        let dirty = is_retryable_pg_err(&err) || client.is_closed();
                        let mapped = Err(map_pg_err(err));
                        return if dirty {
                            PgExecOutcome::Dirty(mapped)
                        } else {
                            PgExecOutcome::Clean(mapped)
                        };
                    }
                },
            };
            let execution_time_ms = exec_start.elapsed().as_millis() as u64;

            let fetch_start = Instant::now();
            let limit = request.fetch_limit;
            let skip_offset = if bounded.offset_applied {
                0
            } else {
                request.offset.unwrap_or(0)
            };
            let mut batch = ResultBatch::new(col_metas, limit.min(1024));
            let mut skipped = 0u64;
            let mut fetched = 0usize;
            let mut has_more = false;

            pin_mut!(row_stream);
            while let Some(row) = tokio::select! {
                _ = self.session_cancel.cancelled() => return PgExecOutcome::Dirty(Err(pg_closed_err())),
                _ = cancel.cancelled() => return PgExecOutcome::Dirty(Err(CoreError::Cancelled)),
                next = row_stream.try_next() => match next {
                    Ok(opt) => opt,
                    Err(err) => return PgExecOutcome::Dirty(Err(map_pg_err(err))),
                },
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
                if let Err(err) = batch.push_row(cells) {
                    return PgExecOutcome::Dirty(Err(err));
                }
                fetched += 1;
            }

            batch.has_more = has_more;
            batch.execution_time_ms = execution_time_ms;
            batch.fetch_time_ms = fetch_start.elapsed().as_millis() as u64;

            // If we stopped early on an unrewritten query (e.g. CALL / explicit high LIMIT),
            // PostgreSQL may still be streaming thousands of unconsumed DataRow frames;
            // discard this pooled connection cleanly so it never blocks future queries.
            if has_more && !bounded.limit_applied {
                trigger_pg_cancel(cancel_token, tls_active, tls_mode);
                PgExecOutcome::Dirty(Ok(batch))
            } else {
                PgExecOutcome::Clean(Ok(batch))
            }
        }
        .await;

        // Only abort the cancel watcher when the query completed normally.
        // If cancelled, let `cancel_watcher` run detached to completion (3s timeout)
        // so the 16-byte PostgreSQL CancelRequest packet reaches the server.
        if cancel.is_cancelled() || self.session_cancel.is_cancelled() {
            drop(cancel_watcher);
        } else {
            done_signal.cancel();
            cancel_watcher.abort();
        }
        outcome
    }
}

fn pg_closed_err() -> CoreError {
    CoreError::ConnectionClosed("PostgreSQL session is closed".to_string())
}

#[async_trait]
impl DatabaseSession for PostgresSession {
    fn engine(&self) -> EngineKind {
        EngineKind::PostgreSql
    }

    fn server_version(&self) -> &str {
        &self.server_version
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
            || self.session_cancel.is_cancelled()
            || self
                .tunnel_closed
                .as_ref()
                .is_some_and(|f| f.load(Ordering::Acquire))
    }

    async fn ping(&self) -> CoreResult<()> {
        let db = self.resolve_target_db(None).await;
        for attempt in 0..2 {
            let lease = self
                .acquire_from_pool(&self.metadata_pool, &db, None)
                .await?;
            let client = Arc::clone(&lease.state().client);
            let res = tokio::select! {
                _ = self.session_cancel.cancelled() => {
                    lease.discard();
                    return Err(pg_closed_err());
                }
                r = tokio::time::timeout(CONNECT_ACQUIRE_TIMEOUT, client.simple_query("SELECT 1")) => r,
            };
            match res {
                Ok(Ok(_)) => return Ok(()),
                Ok(Err(err)) => {
                    let retryable = is_retryable_pg_err(&err);
                    lease.discard();
                    if retryable && attempt == 0 {
                        continue;
                    }
                    return Err(map_pg_err(err));
                }
                Err(_) => {
                    lease.discard();
                    return Err(CoreError::ConnectionFailed(
                        "PostgreSQL ping timed out".to_string(),
                    ));
                }
            }
        }
        unreachable!("ping retry loop always returns")
    }

    async fn close(&self) -> CoreResult<()> {
        self.closed.store(true, Ordering::Release);
        self.session_cancel.cancel();

        if let Some(st) = self.tx_client.lock().await.take() {
            st.abort();
        }
        self.metadata_pool.close_all();
        self.query_pool.close_all();
        if let Some(tunnel) = self.tunnel.lock().await.take() {
            let _ = tunnel.close().await;
        }
        Ok(())
    }

    async fn active_database(&self) -> CoreResult<Option<String>> {
        Ok(self.active_db.read().await.clone())
    }

    async fn set_active_database(&self, database: &str) -> CoreResult<()> {
        self.ensure_open()?;
        // Verify connectivity to the target database via `metadata_pool` WITHOUT
        // aborting any in-flight queries running on other tabs or databases.
        let lease = self
            .acquire_from_pool(&self.metadata_pool, database, None)
            .await?;
        drop(lease);

        if let Ok(mut tx_guard) = self.tx_client.try_lock()
            && !self.in_transaction.load(Ordering::SeqCst)
            && let Some(old) = tx_guard.take()
        {
            old.abort();
        }

        *self.active_db.write().await = Some(database.to_string());
        Ok(())
    }

    async fn list_databases(&self) -> CoreResult<Vec<DatabaseInfo>> {
        let sql = "SELECT d.datname, \
                          pg_encoding_to_char(d.encoding), \
                          d.datcollate, \
                          pg_get_userbyid(d.datdba), \
                          pg_database_size(d.oid) \
                   FROM pg_database d \
                   WHERE d.datistemplate = false \
                   ORDER BY d.datname";
        let rows = self.metadata_query(sql, &[]).await?;
        Ok(rows
            .into_iter()
            .map(|row| DatabaseInfo {
                name: row.get(0),
                charset: row.try_get(1).ok(),
                collation: row.try_get(2).ok(),
                owner: row.try_get(3).ok(),
                size_bytes: row
                    .try_get::<_, i64>(4)
                    .ok()
                    .and_then(|v| u64::try_from(v).ok()),
            })
            .collect())
    }

    async fn list_schemas(&self, database: &str) -> CoreResult<Vec<String>> {
        let sql = "SELECT nspname \
                   FROM pg_namespace \
                   WHERE nspname NOT LIKE 'pg_temp_%' \
                     AND nspname NOT LIKE 'pg_toast_temp_%' \
                   ORDER BY nspname";
        let rows = self.metadata_query_in_db(Some(database), sql, &[]).await?;
        Ok(rows.into_iter().map(|r| r.get(0)).collect())
    }

    async fn list_tables(&self, schema: &str) -> CoreResult<Vec<TableInfo>> {
        self.list_tables_impl(None, schema).await
    }

    async fn list_tables_in_db(
        &self,
        database: &str,
        schema: &str,
    ) -> CoreResult<Vec<TableInfo>> {
        self.list_tables_impl(Some(database), schema).await
    }

    async fn list_views(&self, schema: &str) -> CoreResult<Vec<ViewInfo>> {
        self.list_views_impl(None, schema).await
    }

    async fn list_views_in_db(&self, database: &str, schema: &str) -> CoreResult<Vec<ViewInfo>> {
        self.list_views_impl(Some(database), schema).await
    }

    async fn list_columns(&self, schema: &str, table: &str) -> CoreResult<Vec<ColumnDefinition>> {
        self.list_columns_impl(None, schema, table).await
    }

    async fn list_columns_in_db(
        &self,
        database: &str,
        schema: &str,
        table: &str,
    ) -> CoreResult<Vec<ColumnDefinition>> {
        self.list_columns_impl(Some(database), schema, table).await
    }

    async fn list_indexes(&self, schema: &str, table: &str) -> CoreResult<Vec<IndexInfo>> {
        self.list_indexes_impl(None, schema, table).await
    }

    async fn list_indexes_in_db(
        &self,
        database: &str,
        schema: &str,
        table: &str,
    ) -> CoreResult<Vec<IndexInfo>> {
        self.list_indexes_impl(Some(database), schema, table).await
    }

    async fn list_database_indexes(&self, schema: &str) -> CoreResult<Vec<IndexInfo>> {
        self.list_database_indexes_impl(None, schema).await
    }

    async fn list_database_indexes_in_db(
        &self,
        database: &str,
        schema: &str,
    ) -> CoreResult<Vec<IndexInfo>> {
        self.list_database_indexes_impl(Some(database), schema)
            .await
    }

    async fn list_check_constraints(
        &self,
        schema: &str,
        table: &str,
    ) -> CoreResult<Vec<CheckConstraintInfo>> {
        self.list_check_constraints_impl(None, schema, table).await
    }

    async fn list_check_constraints_in_db(
        &self,
        database: &str,
        schema: &str,
        table: &str,
    ) -> CoreResult<Vec<CheckConstraintInfo>> {
        self.list_check_constraints_impl(Some(database), schema, table)
            .await
    }

    async fn database_ddl(&self, schema: &str) -> CoreResult<String> {
        self.database_ddl_impl(None, schema).await
    }

    async fn database_ddl_in_db(&self, database: &str, schema: &str) -> CoreResult<String> {
        self.database_ddl_impl(Some(database), schema).await
    }

    async fn list_foreign_keys(
        &self,
        schema: &str,
        table: &str,
    ) -> CoreResult<Vec<ForeignKeyInfo>> {
        self.list_foreign_keys_impl(None, schema, table).await
    }

    async fn list_foreign_keys_in_db(
        &self,
        database: &str,
        schema: &str,
        table: &str,
    ) -> CoreResult<Vec<ForeignKeyInfo>> {
        self.list_foreign_keys_impl(Some(database), schema, table)
            .await
    }

    async fn list_triggers(
        &self,
        schema: &str,
        table: Option<&str>,
    ) -> CoreResult<Vec<TriggerInfo>> {
        self.list_triggers_impl(None, schema, table).await
    }

    async fn list_triggers_in_db(
        &self,
        database: &str,
        schema: &str,
        table: Option<&str>,
    ) -> CoreResult<Vec<TriggerInfo>> {
        self.list_triggers_impl(Some(database), schema, table).await
    }

    async fn list_routines(&self, schema: &str) -> CoreResult<Vec<RoutineInfo>> {
        self.list_routines_impl(None, schema).await
    }

    async fn list_routines_in_db(
        &self,
        database: &str,
        schema: &str,
    ) -> CoreResult<Vec<RoutineInfo>> {
        self.list_routines_impl(Some(database), schema).await
    }

    async fn list_sequences(&self, schema: &str) -> CoreResult<Vec<SequenceInfo>> {
        self.list_sequences_impl(None, schema).await
    }

    async fn list_sequences_in_db(
        &self,
        database: &str,
        schema: &str,
    ) -> CoreResult<Vec<SequenceInfo>> {
        self.list_sequences_impl(Some(database), schema).await
    }

    async fn list_events(&self, _database: &str) -> CoreResult<Vec<EventInfo>> {
        Ok(Vec::new())
    }

    async fn table_ddl(&self, schema: &str, table: &str) -> CoreResult<String> {
        self.table_ddl_impl(None, schema, table).await
    }

    async fn table_ddl_in_db(
        &self,
        database: &str,
        schema: &str,
        table: &str,
    ) -> CoreResult<String> {
        self.table_ddl_impl(Some(database), schema, table).await
    }

    async fn execute_query(
        &self,
        request: QueryRequest,
        cancel: CancellationToken,
    ) -> CoreResult<ResultBatch> {
        self.ensure_open()?;
        check_read_only(&request.sql, self.read_only)?;
        if cancel.is_cancelled() {
            return Err(CoreError::Cancelled);
        }

        let target_db = self.resolve_target_db(request.database.as_deref()).await;
        let use_tx_client = !self.auto_commit.load(Ordering::SeqCst)
            || self.in_transaction.load(Ordering::SeqCst)
            || requires_pinned_session(&request.sql);

        if use_tx_client {
            let allow_retry = self.auto_commit.load(Ordering::SeqCst)
                && !self.in_transaction.load(Ordering::SeqCst);
            let max_attempts = if allow_retry { 2 } else { 1 };
            let mut guard = self.tx_client.lock().await;

            for attempt in 0..max_attempts {
                let st = self.ensure_tx_client(&mut guard, &target_db).await?;

                // If manual transaction mode is active and no transaction has started yet, start one.
                if !self.auto_commit.load(Ordering::SeqCst)
                    && !self.in_transaction.swap(true, Ordering::SeqCst)
                    && let Err(err) = st.client.batch_execute("BEGIN").await
                {
                    self.in_transaction.store(false, Ordering::SeqCst);
                    if let Some(dead) = guard.take() {
                        dead.abort();
                    }
                    return Err(map_pg_err(err));
                }

                let outcome = self.execute_query_on_state(st, &request, &cancel).await;
                match outcome {
                    PgExecOutcome::Clean(res) => {
                        if res.is_ok()
                            && let Some(tx_open) = transaction_boundary_transition(&request.sql)
                        {
                            self.in_transaction.store(tx_open, Ordering::SeqCst);
                        }
                        return res;
                    }
                    PgExecOutcome::Dirty(res) => {
                        let cancelled = cancel.is_cancelled()
                            || matches!(res, Err(CoreError::Cancelled));
                        let retryable = allow_retry
                            && attempt == 0
                            && !cancelled
                            && res.as_ref().is_err_and(CoreError::is_connection_lost);
                        if let Some(dead) = guard.take() {
                            dead.abort();
                        }
                        self.in_transaction.store(false, Ordering::SeqCst);
                        if retryable {
                            tracing::debug!(
                                "Retrying PostgreSQL query on fresh pinned client after stale socket"
                            );
                            continue;
                        }
                        return res;
                    }
                }
            }
            unreachable!("PostgreSQL tx_client retry loop always returns")
        } else {
            for attempt in 0..2 {
                let lease = self
                    .acquire_from_pool(&self.query_pool, &target_db, Some(&cancel))
                    .await?;
                let outcome = self
                    .execute_query_on_state(lease.state(), &request, &cancel)
                    .await;
                match outcome {
                    PgExecOutcome::Clean(res) => return res,
                    PgExecOutcome::Dirty(res) => {
                        let cancelled = cancel.is_cancelled()
                            || matches!(res, Err(CoreError::Cancelled));
                        let retryable = attempt == 0
                            && !cancelled
                            && res.as_ref().is_err_and(CoreError::is_connection_lost);
                        lease.discard();
                        if retryable {
                            tracing::debug!(
                                "Retrying PostgreSQL query on fresh pooled client after stale socket"
                            );
                            continue;
                        }
                        return res;
                    }
                }
            }
            unreachable!("PostgreSQL query_pool retry loop always returns")
        }
    }

    async fn execute_transaction(
        &self,
        statements: &[String],
        in_existing_tx: bool,
        cancel: CancellationToken,
    ) -> CoreResult<u64> {
        if statements.is_empty() {
            return Ok(0);
        }
        self.ensure_open()?;
        for stmt in statements {
            if !stmt.trim().is_empty() {
                check_read_only(stmt, self.read_only)?;
            }
        }

        let target_db = self.resolve_target_db(None).await;
        let (begin_sql, commit_sql, rollback_sql) = if in_existing_tx {
            (
                "SAVEPOINT rbeaver_grid_persist",
                "RELEASE SAVEPOINT rbeaver_grid_persist",
                "ROLLBACK TO SAVEPOINT rbeaver_grid_persist",
            )
        } else {
            ("BEGIN", "COMMIT", "ROLLBACK")
        };

        let mut guard = self.tx_client.lock().await;
        let st = self.ensure_tx_client(&mut guard, &target_db).await?;

        if let Err(err) = st.client.batch_execute(begin_sql).await {
            if let Some(dead) = guard.take() {
                dead.abort();
            }
            self.in_transaction.store(false, Ordering::SeqCst);
            return Err(map_pg_err(err));
        }

        let mut total_affected = 0u64;
        for stmt in statements {
            let trimmed = stmt.trim();
            if trimmed.is_empty() {
                continue;
            }
            let req = QueryRequest::new(trimmed).with_limit(1);
            match self.execute_query_on_state(st, &req, &cancel).await {
                PgExecOutcome::Clean(Ok(batch)) => {
                    total_affected = total_affected.saturating_add(batch.affected_rows.unwrap_or(0));
                }
                PgExecOutcome::Clean(Err(err)) => {
                    let _ = st.client.batch_execute(rollback_sql).await;
                    return Err(err);
                }
                PgExecOutcome::Dirty(res) => {
                    if let Some(dead) = guard.take() {
                        dead.abort();
                    }
                    self.in_transaction.store(false, Ordering::SeqCst);
                    return Err(res.err().unwrap_or_else(pg_closed_err));
                }
            }
        }

        if let Err(err) = st.client.batch_execute(commit_sql).await {
            if let Some(dead) = guard.take() {
                dead.abort();
            }
            self.in_transaction.store(false, Ordering::SeqCst);
            return Err(map_pg_err(err));
        }

        Ok(total_affected)
    }

    async fn set_auto_commit(&self, enabled: bool) -> CoreResult<()> {
        self.ensure_open()?;
        self.auto_commit.store(enabled, Ordering::SeqCst);
        if enabled && self.in_transaction.swap(false, Ordering::SeqCst) {
            let mut guard = self.tx_client.lock().await;
            if let Some(st) = guard.as_ref()
                && let Err(err) = st.client.batch_execute("COMMIT").await
            {
                if let Some(dead) = guard.take() {
                    dead.abort();
                }
                return Err(map_pg_err(err));
            }
        }
        Ok(())
    }

    async fn commit(&self) -> CoreResult<()> {
        self.ensure_open()?;
        let mut guard = self.tx_client.lock().await;
        self.in_transaction.store(false, Ordering::SeqCst);
        if let Some(st) = guard.as_ref()
            && let Err(err) = st.client.batch_execute("COMMIT").await
        {
            if let Some(dead) = guard.take() {
                dead.abort();
            }
            return Err(map_pg_err(err));
        }
        Ok(())
    }

    async fn rollback(&self) -> CoreResult<()> {
        self.ensure_open()?;
        let mut guard = self.tx_client.lock().await;
        self.in_transaction.store(false, Ordering::SeqCst);
        if let Some(st) = guard.as_ref()
            && let Err(err) = st.client.batch_execute("ROLLBACK").await
        {
            if let Some(dead) = guard.take() {
                dead.abort();
            }
            return Err(map_pg_err(err));
        }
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
        .application_name("RBeaver")
        .connect_timeout(CONNECT_ACQUIRE_TIMEOUT)
        .keepalives(true)
        .keepalives_idle(TCP_KEEPALIVE_IDLE);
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
        TlsMode::Disable => connect_no_tls(&pg_cfg, database).await,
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
                        database: database.to_string(),
                        client: Arc::new(client),
                        cancel_token,
                        tls_active: true,
                        conn_task,
                        last_used: Instant::now(),
                    })
                }
                Err(tls_err) => {
                    tracing::debug!(
                        "PostgreSQL TLS preferred handshake failed ({tls_err}); falling back to NoTls"
                    );
                    connect_no_tls(&pg_cfg, database).await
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
                database: database.to_string(),
                client: Arc::new(client),
                cancel_token,
                tls_active: true,
                conn_task,
                last_used: Instant::now(),
            })
        }
    }
}

async fn connect_no_tls(pg_cfg: &Config, database: &str) -> CoreResult<PgClientState> {
    let (client, connection) = pg_cfg.connect(NoTls).await.map_err(map_pg_connect_err)?;
    let cancel_token = client.cancel_token();
    let conn_task = tokio::spawn(async move {
        if let Err(err) = connection.await {
            tracing::debug!("PostgreSQL plaintext connection terminated: {err}");
        }
    });
    Ok(PgClientState {
        database: database.to_string(),
        client: Arc::new(client),
        cancel_token,
        tls_active: false,
        conn_task,
        last_used: Instant::now(),
    })
}

async fn send_pg_cancel(cancel_token: CancelToken, tls_active: bool, tls_mode: TlsMode) {
    let _ = tokio::time::timeout(Duration::from_secs(3), async move {
        if tls_active {
            if let Ok(connector) = build_rustls_connector(tls_mode) {
                let _ = cancel_token.cancel_query(connector).await;
            }
        } else {
            let _ = cancel_token.cancel_query(NoTls).await;
        }
    })
    .await;
}

fn trigger_pg_cancel(cancel_token: CancelToken, tls_active: bool, tls_mode: TlsMode) {
    tokio::spawn(send_pg_cancel(cancel_token, tls_active, tls_mode));
}

fn is_pg_conn_lost_sqlstate(code: &str) -> bool {
    // 57P01: admin_shutdown
    // 57P02: crash_shutdown
    // 57P03: cannot_connect_now
    matches!(code, "57P01" | "57P02" | "57P03")
}

fn is_retryable_pg_err(err: &tokio_postgres::Error) -> bool {
    if err.is_closed() {
        return true;
    }
    match err.as_db_error() {
        None => true,
        Some(db_err) => is_pg_conn_lost_sqlstate(db_err.code().code()),
    }
}

fn map_pg_connect_err(err: tokio_postgres::Error) -> CoreError {
    if let Some(db_err) = err.as_db_error() {
        let code = db_err.code().code();
        if code == "28P01" || code == "28000" {
            return CoreError::AuthenticationFailed(db_err.message().to_string());
        }
        return CoreError::ConnectionFailed(format!("{} (SQLSTATE {code})", db_err.message()));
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
        if is_pg_conn_lost_sqlstate(code) {
            return CoreError::ConnectionClosed(db_err.message().to_string());
        }
        return CoreError::QueryFailed {
            message: db_err.message().to_string(),
            code: Some(code.to_string()),
            sql_state: Some(code.to_string()),
        };
    }
    CoreError::ConnectionClosed(err.to_string())
}
