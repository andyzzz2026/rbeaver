use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use mysql_async::prelude::Queryable;
use mysql_async::{
    Conn, Opts, OptsBuilder, Params, Pool, PoolConstraints, PoolOpts, Row, SslOpts, Value,
};
use rbeaver_core::{
    CheckConstraintInfo, ColumnDefinition, ConnectionConfig, ConnectionSecrets, CoreError,
    CoreResult, DatabaseDriver, DatabaseInfo, DatabaseSession, EngineKind, EventInfo,
    ForeignKeyInfo, IndexInfo, QueryRequest, ResultBatch, RoutineInfo, RoutineKind, SequenceInfo,
    SshTunnel, TableInfo, TlsMode, TriggerInfo, ViewInfo, apply_fetch_limit_if_unbounded,
    check_read_only, requires_pinned_session, transaction_boundary_transition,
};
use tokio::sync::{Mutex, RwLock};
use tokio_util::sync::CancellationToken;

use crate::types::{column_to_meta, mysql_value_to_cell};

const CONNECT_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(15);
const METADATA_OP_TIMEOUT: Duration = Duration::from_secs(30);
const DRAIN_RESULT_TIMEOUT: Duration = Duration::from_millis(250);
const DISCONNECT_TIMEOUT: Duration = Duration::from_millis(400);
const POOL_DISCONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const POOL_IDLE_TTL: Duration = Duration::from_secs(60);
const TCP_KEEPALIVE_IDLE: Duration = Duration::from_secs(30);

const METADATA_POOL_MAX: usize = 3;
const QUERY_POOL_MAX: usize = 4;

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

/// Active MySQL / MariaDB session with 3-lane async connection isolation:
///
/// - `metadata_pool` (`min=0, max=3`): dedicated to Navigator, Object Viewer, Table Properties,
///   and Autocomplete metadata queries so they are never blocked by slow data fetches.
/// - `query_pool` (`min=0, max=4`): concurrent auto-commit Data Grid / Table Data / SQL queries.
/// - `tx_conn` (`1` lazy pinned connection): Manual transaction mode (`auto_commit = false`),
///   `execute_transaction`, and explicit session-pinned statements (`BEGIN`, `SET`, `TEMP TABLE`).
pub struct MySqlSession {
    engine: EngineKind,
    server_version: String,
    read_only: bool,
    control_opts: Opts,
    metadata_pool: Pool,
    query_pool: Pool,
    tx_conn: Mutex<Option<Conn>>,
    auto_commit: AtomicBool,
    in_explicit_tx: AtomicBool,
    active_db: RwLock<Option<String>>,
    /// Tracks each pooled/pinned MySQL connection's currently selected database by `conn.id()`
    /// so we only issue `USE <db>` when switching context on that specific connection.
    conn_db_map: RwLock<HashMap<u32, String>>,
    tunnel: Mutex<Option<SshTunnel>>,
    tunnel_closed: Option<Arc<AtomicBool>>,
    session_cancel: CancellationToken,
    closed: AtomicBool,
}

enum ConnExecOutcome {
    Clean(CoreResult<ResultBatch>),
    Dirty(CoreResult<ResultBatch>),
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

        let tunnel_closed = tunnel.as_ref().map(SshTunnel::closed_flag);

        let (connect_host, connect_port) = match &tunnel {
            Some(t) => (t.local_host().to_string(), t.local_port()),
            None => (config.host.clone(), config.port),
        };

        let (metadata_pool, mut probe_conn, resolved_ssl) =
            connect_pool_with_tls(config, secrets, &connect_host, connect_port).await?;

        let version: String = match tokio::time::timeout(
            CONNECT_ACQUIRE_TIMEOUT,
            probe_conn.query_first::<String, _>("SELECT VERSION()"),
        )
        .await
        {
            Ok(Ok(Some(v))) => v,
            Ok(Ok(None)) => {
                let (maj, min, patch) = probe_conn.server_version();
                format!("{maj}.{min}.{patch}")
            }
            Ok(Err(e)) => return Err(map_mysql_err(e)),
            Err(_) => {
                return Err(CoreError::ConnectionFailed(
                    "Timed out reading MySQL server version".to_string(),
                ));
            }
        };

        let active_db: Option<String> = match tokio::time::timeout(
            CONNECT_ACQUIRE_TIMEOUT,
            probe_conn.query_first::<Option<String>, _>("SELECT DATABASE()"),
        )
        .await
        {
            Ok(Ok(opt)) => opt.flatten(),
            Ok(Err(e)) => return Err(map_mysql_err(e)),
            Err(_) => {
                return Err(CoreError::ConnectionFailed(
                    "Timed out reading initial MySQL database".to_string(),
                ));
            }
        };

        let mut initial_db_map = HashMap::new();
        if let Some(ref db) = active_db {
            initial_db_map.insert(probe_conn.id(), db.clone());
        }
        // Return warm probe connection back into `metadata_pool` immediately.
        drop(probe_conn);

        let query_opts = build_opts(
            config,
            secrets,
            &connect_host,
            connect_port,
            resolved_ssl.clone(),
            Some(make_pool_opts(QUERY_POOL_MAX)),
        );
        let control_opts = build_opts(
            config,
            secrets,
            &connect_host,
            connect_port,
            resolved_ssl,
            None,
        );
        let query_pool = Pool::new(query_opts);

        Ok(Self {
            engine: config.engine,
            server_version: version,
            read_only: config.read_only,
            control_opts,
            metadata_pool,
            query_pool,
            tx_conn: Mutex::new(None),
            auto_commit: AtomicBool::new(true),
            in_explicit_tx: AtomicBool::new(false),
            active_db: RwLock::new(active_db),
            conn_db_map: RwLock::new(initial_db_map),
            tunnel: Mutex::new(tunnel),
            tunnel_closed,
            session_cancel: CancellationToken::new(),
            closed: AtomicBool::new(false),
        })
    }

    fn ensure_open(&self) -> CoreResult<()> {
        if self.is_closed() {
            Err(closed_err())
        } else {
            Ok(())
        }
    }

    async fn acquire_pooled_conn(
        &self,
        pool: &Pool,
        cancel: Option<&CancellationToken>,
    ) -> CoreResult<Conn> {
        self.ensure_open()?;
        let get_fut = pool.get_conn();
        let res = match cancel {
            Some(tok) => {
                tokio::select! {
                    _ = self.session_cancel.cancelled() => return Err(closed_err()),
                    _ = tok.cancelled() => return Err(CoreError::Cancelled),
                    r = tokio::time::timeout(CONNECT_ACQUIRE_TIMEOUT, get_fut) => r,
                }
            }
            None => {
                tokio::select! {
                    _ = self.session_cancel.cancelled() => return Err(closed_err()),
                    r = tokio::time::timeout(CONNECT_ACQUIRE_TIMEOUT, get_fut) => r,
                }
            }
        };

        match res {
            Ok(Ok(conn)) => Ok(conn),
            Ok(Err(err)) => Err(map_mysql_connect_err(err)),
            Err(_) => Err(CoreError::ConnectionFailed(format!(
                "Timed out after {}s waiting for an available MySQL connection",
                CONNECT_ACQUIRE_TIMEOUT.as_secs()
            ))),
        }
    }

    async fn open_direct_conn(&self) -> CoreResult<Conn> {
        self.ensure_open()?;
        let res = tokio::select! {
            _ = self.session_cancel.cancelled() => return Err(closed_err()),
            r = tokio::time::timeout(CONNECT_ACQUIRE_TIMEOUT, Conn::new(self.control_opts.clone())) => r,
        };
        match res {
            Ok(Ok(conn)) => Ok(conn),
            Ok(Err(err)) => Err(map_mysql_connect_err(err)),
            Err(_) => Err(CoreError::ConnectionFailed(format!(
                "Timed out after {}s opening dedicated MySQL transaction connection",
                CONNECT_ACQUIRE_TIMEOUT.as_secs()
            ))),
        }
    }

    async fn ensure_conn_database(&self, conn: &mut Conn, database: &str) -> Result<(), mysql_async::Error> {
        let conn_id = conn.id();
        {
            let map = self.conn_db_map.read().await;
            if map.get(&conn_id).map(String::as_str) == Some(database) {
                return Ok(());
            }
        }
        let db_sql = format!("USE {}", self.engine.quote_ident(database));
        conn.query_drop(db_sql).await?;
        self.conn_db_map
            .write()
            .await
            .insert(conn_id, database.to_string());
        Ok(())
    }

    async fn forget_and_discard_conn(&self, conn: Conn, send_kill: bool) {
        let conn_id = conn.id();
        self.conn_db_map.write().await.remove(&conn_id);
        discard_dirty_conn(conn, conn_id, self.control_opts.clone(), send_kill);
    }

    /// Executes a parameterized metadata query on `metadata_pool` with a 30s timeout
    /// and 1 automatic retry if a stale idle connection was closed by the server/firewall.
    async fn metadata_exec<P>(&self, sql: &str, params: P) -> CoreResult<Vec<Row>>
    where
        P: Into<Params> + Clone + Send,
    {
        for attempt in 0..2 {
            let mut conn = self.acquire_pooled_conn(&self.metadata_pool, None).await?;
            let p = params.clone();
            let op_res = tokio::select! {
                _ = self.session_cancel.cancelled() => {
                    self.forget_and_discard_conn(conn, true).await;
                    return Err(closed_err());
                }
                r = tokio::time::timeout(METADATA_OP_TIMEOUT, conn.exec::<Row, _, _>(sql, p)) => r,
            };

            match op_res {
                Ok(Ok(rows)) => return Ok(rows),
                Ok(Err(err)) => {
                    let retryable = is_retryable_mysql_err(&err);
                    if retryable || is_fatal_mysql_err(&err) {
                        self.forget_and_discard_conn(conn, false).await;
                        if retryable && attempt == 0 {
                            tracing::debug!("Retrying MySQL metadata query after stale connection: {err}");
                            continue;
                        }
                    }
                    return Err(map_mysql_err(err));
                }
                Err(_) => {
                    self.forget_and_discard_conn(conn, true).await;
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
        unreachable!("metadata_exec retry loop always returns")
    }

    /// Executes a simple non-parameterized metadata query returning rows on `metadata_pool`.
    async fn metadata_query_rows(&self, sql: &str) -> CoreResult<Vec<Row>> {
        for attempt in 0..2 {
            let mut conn = self.acquire_pooled_conn(&self.metadata_pool, None).await?;
            let op_res = tokio::select! {
                _ = self.session_cancel.cancelled() => {
                    self.forget_and_discard_conn(conn, true).await;
                    return Err(closed_err());
                }
                r = tokio::time::timeout(METADATA_OP_TIMEOUT, conn.query::<Row, _>(sql)) => r,
            };

            match op_res {
                Ok(Ok(rows)) => return Ok(rows),
                Ok(Err(err)) => {
                    let retryable = is_retryable_mysql_err(&err);
                    if retryable || is_fatal_mysql_err(&err) {
                        self.forget_and_discard_conn(conn, false).await;
                        if retryable && attempt == 0 {
                            tracing::debug!("Retrying MySQL metadata query after stale connection: {err}");
                            continue;
                        }
                    }
                    return Err(map_mysql_err(err));
                }
                Err(_) => {
                    self.forget_and_discard_conn(conn, true).await;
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
        unreachable!("metadata_query_rows retry loop always returns")
    }

    /// Executes a metadata query returning the first row (e.g. `SHOW CREATE TABLE`) on `metadata_pool`.
    async fn metadata_query_first(&self, sql: &str) -> CoreResult<Option<Row>> {
        for attempt in 0..2 {
            let mut conn = self.acquire_pooled_conn(&self.metadata_pool, None).await?;
            let op_res = tokio::select! {
                _ = self.session_cancel.cancelled() => {
                    self.forget_and_discard_conn(conn, true).await;
                    return Err(closed_err());
                }
                r = tokio::time::timeout(METADATA_OP_TIMEOUT, conn.query_first::<Row, _>(sql)) => r,
            };

            match op_res {
                Ok(Ok(row)) => return Ok(row),
                Ok(Err(err)) => {
                    let retryable = is_retryable_mysql_err(&err);
                    if retryable || is_fatal_mysql_err(&err) {
                        self.forget_and_discard_conn(conn, false).await;
                        if retryable && attempt == 0 {
                            tracing::debug!("Retrying MySQL metadata query after stale connection: {err}");
                            continue;
                        }
                    }
                    return Err(map_mysql_err(err));
                }
                Err(_) => {
                    self.forget_and_discard_conn(conn, true).await;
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
        unreachable!("metadata_query_first retry loop always returns")
    }

    async fn ensure_tx_conn<'a>(&self, guard: &'a mut Option<Conn>) -> CoreResult<&'a mut Conn> {
        self.ensure_open()?;
        if guard.is_none() {
            let mut conn = self.open_direct_conn().await?;
            if let Some(db) = self.active_db.read().await.clone()
                && let Err(err) = self.ensure_conn_database(&mut conn, &db).await
            {
                self.forget_and_discard_conn(conn, false).await;
                return Err(map_mysql_err(err));
            }
            if !self.auto_commit.load(Ordering::SeqCst)
                && let Err(err) = conn.query_drop("SET autocommit = 0").await
            {
                self.forget_and_discard_conn(conn, false).await;
                return Err(map_mysql_err(err));
            }
            *guard = Some(conn);
        }
        Ok(guard.as_mut().expect("tx_conn initialized"))
    }

    async fn execute_query_on_conn(
        &self,
        conn: &mut Conn,
        request: &QueryRequest,
        target_db: Option<&str>,
        cancel: &CancellationToken,
    ) -> ConnExecOutcome {
        if let Some(db) = target_db {
            let use_res = tokio::select! {
                _ = self.session_cancel.cancelled() => return ConnExecOutcome::Dirty(Err(closed_err())),
                _ = cancel.cancelled() => return ConnExecOutcome::Dirty(Err(CoreError::Cancelled)),
                r = tokio::time::timeout(CONNECT_ACQUIRE_TIMEOUT, self.ensure_conn_database(conn, db)) => r,
            };
            match use_res {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    let mapped = Err(map_mysql_err_with_flag(&err));
                    return if is_fatal_mysql_err(&err) || is_retryable_mysql_err(&err) {
                        ConnExecOutcome::Dirty(mapped)
                    } else {
                        ConnExecOutcome::Clean(mapped)
                    };
                }
                Err(_) => {
                    return ConnExecOutcome::Dirty(Err(CoreError::QueryFailed {
                        message: format!("Timed out switching database context to '{db}'"),
                        code: None,
                        sql_state: None,
                    }));
                }
            }
        }

        let bounded = apply_fetch_limit_if_unbounded(
            &request.sql,
            self.engine,
            request.fetch_limit,
            request.offset,
        );

        let target_conn_id = conn.id();
        let done_signal = CancellationToken::new();
        let kill_watcher = {
            let cancel_clone = cancel.clone();
            let session_cancel_clone = self.session_cancel.clone();
            let done_clone = done_signal.clone();
            let control_opts = self.control_opts.clone();
            tokio::spawn(async move {
                tokio::select! {
                    _ = done_clone.cancelled() => {}
                    _ = cancel_clone.cancelled() => {
                        send_kill_query(control_opts, target_conn_id).await;
                    }
                    _ = session_cancel_clone.cancelled() => {
                        send_kill_query(control_opts, target_conn_id).await;
                    }
                }
            })
        };

        let outcome = async {
            let exec_start = Instant::now();
            let mut query_result = tokio::select! {
                _ = self.session_cancel.cancelled() => return ConnExecOutcome::Dirty(Err(closed_err())),
                _ = cancel.cancelled() => return ConnExecOutcome::Dirty(Err(CoreError::Cancelled)),
                res = conn.query_iter(&bounded.sql) => match res {
                    Ok(qr) => qr,
                    Err(err) => {
                        let dirty = is_fatal_mysql_err(&err) || is_retryable_mysql_err(&err);
                        let mapped = Err(map_mysql_err(err));
                        return if dirty {
                            ConnExecOutcome::Dirty(mapped)
                        } else {
                            ConnExecOutcome::Clean(mapped)
                        };
                    }
                },
            };
            let execution_time_ms = exec_start.elapsed().as_millis() as u64;

            let col_metas: Vec<_> = query_result
                .columns_ref()
                .iter()
                .map(column_to_meta)
                .collect();

            if col_metas.is_empty() {
                let affected = query_result.affected_rows();
                let drop_ok = tokio::time::timeout(DRAIN_RESULT_TIMEOUT, query_result.drop_result())
                    .await
                    .is_ok_and(|r| r.is_ok());
                let batch = ResultBatch::from_affected_rows(affected, execution_time_ms);
                return if drop_ok {
                    ConnExecOutcome::Clean(Ok(batch))
                } else {
                    ConnExecOutcome::Dirty(Ok(batch))
                };
            }

            let fetch_start = Instant::now();
            let limit = request.fetch_limit;
            let skip_offset = if bounded.offset_applied {
                0
            } else {
                request.offset.unwrap_or(0)
            };
            let col_types: Vec<_> = col_metas.iter().map(|c| c.data_type).collect();
            let mut batch = ResultBatch::new(col_metas, limit.min(1024));

            let mut skipped = 0u64;
            let mut fetched = 0usize;
            let mut has_more = false;

            while let Some(row) = tokio::select! {
                _ = self.session_cancel.cancelled() => {
                    return ConnExecOutcome::Dirty(Err(closed_err()));
                }
                _ = cancel.cancelled() => {
                    return ConnExecOutcome::Dirty(Err(CoreError::Cancelled));
                }
                next = query_result.next() => match next {
                    Ok(row_opt) => row_opt,
                    Err(err) => return ConnExecOutcome::Dirty(Err(map_mysql_err(err))),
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
                let raw_values = row.unwrap_raw();
                let mut cells = Vec::with_capacity(col_types.len());
                for (opt_val, &col_type) in raw_values.into_iter().zip(col_types.iter()) {
                    let val = opt_val.unwrap_or(Value::NULL);
                    cells.push(mysql_value_to_cell(val, col_type));
                }
                if let Err(err) = batch.push_row(cells) {
                    return ConnExecOutcome::Dirty(Err(err));
                }
                fetched += 1;
            }

            // Drain any remaining rows with a tight timeout. When `apply_fetch_limit_if_unbounded`
            // added `LIMIT (limit + 1)`, at most 0 rows remain and `drop_result` returns immediately.
            // For non-rewritable statements (e.g. `CALL proc()` returning millions of rows),
            // timing out after 250ms returns `batch` immediately and discards the dirty connection.
            let clean_drain =
                tokio::time::timeout(DRAIN_RESULT_TIMEOUT, query_result.drop_result())
                    .await
                    .is_ok_and(|r| r.is_ok());

            batch.has_more = has_more;
            batch.execution_time_ms = execution_time_ms;
            batch.fetch_time_ms = fetch_start.elapsed().as_millis() as u64;

            if clean_drain {
                ConnExecOutcome::Clean(Ok(batch))
            } else {
                ConnExecOutcome::Dirty(Ok(batch))
            }
        }
        .await;

        // Only abort the kill watcher when the query finished normally.
        // If cancelled, let `kill_watcher` run detached to completion (3s timeout)
        // so `KILL QUERY <conn_id>` is guaranteed to reach MySQL/MariaDB.
        if cancel.is_cancelled() || self.session_cancel.is_cancelled() {
            drop(kill_watcher);
        } else {
            done_signal.cancel();
            kill_watcher.abort();
        }
        outcome
    }
}

fn closed_err() -> CoreError {
    CoreError::ConnectionClosed("MySQL session is closed".to_string())
}

#[async_trait]
impl DatabaseSession for MySqlSession {
    fn engine(&self) -> EngineKind {
        self.engine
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
        for attempt in 0..2 {
            let mut conn = self.acquire_pooled_conn(&self.metadata_pool, None).await?;
            let res = tokio::select! {
                _ = self.session_cancel.cancelled() => {
                    self.forget_and_discard_conn(conn, false).await;
                    return Err(closed_err());
                }
                r = tokio::time::timeout(CONNECT_ACQUIRE_TIMEOUT, conn.ping()) => r,
            };
            match res {
                Ok(Ok(())) => return Ok(()),
                Ok(Err(err)) => {
                    let retryable = is_retryable_mysql_err(&err);
                    self.forget_and_discard_conn(conn, false).await;
                    if retryable && attempt == 0 {
                        continue;
                    }
                    return Err(map_mysql_err(err));
                }
                Err(_) => {
                    self.forget_and_discard_conn(conn, false).await;
                    return Err(CoreError::ConnectionFailed("MySQL ping timed out".to_string()));
                }
            }
        }
        unreachable!("ping retry loop always returns")
    }

    async fn close(&self) -> CoreResult<()> {
        self.closed.store(true, Ordering::Release);
        self.session_cancel.cancel();

        if let Some(conn) = self.tx_conn.lock().await.take() {
            let _ = tokio::time::timeout(Duration::from_secs(2), conn.disconnect()).await;
        }
        self.conn_db_map.write().await.clear();

        let meta_pool = self.metadata_pool.clone();
        let query_pool = self.query_pool.clone();
        let _ = tokio::time::timeout(POOL_DISCONNECT_TIMEOUT, async move {
            let _ = tokio::join!(meta_pool.disconnect(), query_pool.disconnect());
        })
        .await;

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
        // Validate the database exists on `metadata_pool` (never blocks query tabs).
        let mut conn = self.acquire_pooled_conn(&self.metadata_pool, None).await?;
        let use_res = tokio::time::timeout(
            CONNECT_ACQUIRE_TIMEOUT,
            self.ensure_conn_database(&mut conn, database),
        )
        .await;
        match use_res {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                if is_fatal_mysql_err(&err) || is_retryable_mysql_err(&err) {
                    self.forget_and_discard_conn(conn, false).await;
                }
                return Err(map_mysql_err(err));
            }
            Err(_) => {
                self.forget_and_discard_conn(conn, true).await;
                return Err(CoreError::QueryFailed {
                    message: format!("Timed out switching database to '{database}'"),
                    code: None,
                    sql_state: None,
                });
            }
        }
        drop(conn);

        // Also update `tx_conn` if one is already open and not busy.
        if let Ok(mut tx_guard) = self.tx_conn.try_lock()
            && let Some(ref mut tx_c) = *tx_guard
        {
            let _ = tokio::time::timeout(
                Duration::from_secs(5),
                self.ensure_conn_database(tx_c, database),
            )
            .await;
        }

        *self.active_db.write().await = Some(database.to_string());
        Ok(())
    }

    async fn list_databases(&self) -> CoreResult<Vec<DatabaseInfo>> {
        let sql = "SELECT SCHEMA_NAME, DEFAULT_CHARACTER_SET_NAME, DEFAULT_COLLATION_NAME \
                   FROM information_schema.SCHEMATA \
                   ORDER BY SCHEMA_NAME";
        match self.metadata_query_rows(sql).await {
            Ok(rows) => Ok(rows
                .into_iter()
                .map(|row| DatabaseInfo {
                    name: row.get(0).unwrap_or_default(),
                    charset: row.get::<Option<String>, _>(1).flatten(),
                    collation: row.get::<Option<String>, _>(2).flatten(),
                    owner: None,
                    size_bytes: None,
                })
                .collect()),
            Err(_) => {
                let rows = self.metadata_query_rows("SHOW DATABASES").await?;
                Ok(rows
                    .into_iter()
                    .map(|row| DatabaseInfo {
                        name: row.get(0).unwrap_or_default(),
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
        let sql = "SELECT TABLE_SCHEMA, TABLE_NAME, ENGINE, AUTO_INCREMENT, TABLE_ROWS, \
                          DATA_LENGTH, INDEX_LENGTH, TABLE_COLLATION, TABLE_COMMENT \
                   FROM information_schema.TABLES \
                   WHERE TABLE_SCHEMA = ? AND TABLE_TYPE = 'BASE TABLE' \
                   ORDER BY TABLE_NAME";
        let rows = self.metadata_exec(sql, (database,)).await?;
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
        let sql = "SELECT TABLE_SCHEMA, TABLE_NAME, VIEW_DEFINITION \
                   FROM information_schema.VIEWS \
                   WHERE TABLE_SCHEMA = ? \
                   ORDER BY TABLE_NAME";
        let rows = self.metadata_exec(sql, (database,)).await?;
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
        let sql = "SELECT COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE, COLUMN_DEFAULT, \
                          COLUMN_KEY, EXTRA, COLUMN_COMMENT, ORDINAL_POSITION \
                   FROM information_schema.COLUMNS \
                   WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? \
                   ORDER BY ORDINAL_POSITION";
        let rows = self.metadata_exec(sql, (database, table)).await?;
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
        let sql = "SELECT INDEX_NAME, TABLE_NAME, COLUMN_NAME, NON_UNIQUE, \
                          INDEX_TYPE, INDEX_COMMENT \
                   FROM information_schema.STATISTICS \
                   WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? \
                   ORDER BY INDEX_NAME, SEQ_IN_INDEX";
        let rows = self.metadata_exec(sql, (database, table)).await?;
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
        let rows = self.metadata_exec(sql, (database, table)).await?;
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
        let rows = if let Some(t) = table {
            let sql = "SELECT TRIGGER_NAME, EVENT_OBJECT_TABLE, ACTION_TIMING, \
                              EVENT_MANIPULATION, ACTION_STATEMENT \
                       FROM information_schema.TRIGGERS \
                       WHERE TRIGGER_SCHEMA = ? AND EVENT_OBJECT_TABLE = ? \
                       ORDER BY TRIGGER_NAME";
            self.metadata_exec(sql, (database, t)).await?
        } else {
            let sql = "SELECT TRIGGER_NAME, EVENT_OBJECT_TABLE, ACTION_TIMING, \
                              EVENT_MANIPULATION, ACTION_STATEMENT \
                       FROM information_schema.TRIGGERS \
                       WHERE TRIGGER_SCHEMA = ? \
                       ORDER BY TRIGGER_NAME";
            self.metadata_exec(sql, (database,)).await?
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
        let sql = "SELECT ROUTINE_SCHEMA, ROUTINE_NAME, ROUTINE_TYPE, \
                          DTD_IDENTIFIER, ROUTINE_DEFINITION \
                   FROM information_schema.ROUTINES \
                   WHERE ROUTINE_SCHEMA = ? \
                   ORDER BY ROUTINE_NAME";
        let rows = self.metadata_exec(sql, (database,)).await?;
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
        let sql = "SELECT TABLE_SCHEMA, TABLE_NAME \
                   FROM information_schema.TABLES \
                   WHERE TABLE_SCHEMA = ? AND TABLE_TYPE = 'SEQUENCE' \
                   ORDER BY TABLE_NAME";
        let rows = self.metadata_exec(sql, (database,)).await?;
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
        let sql = "SELECT EVENT_SCHEMA, EVENT_NAME, STATUS, \
                          COALESCE(CONCAT('EVERY ', INTERVAL_VALUE, ' ', INTERVAL_FIELD), \
                                   CAST(EXECUTE_AT AS CHAR)) AS SCHEDULE, \
                          EVENT_DEFINITION \
                   FROM information_schema.EVENTS \
                   WHERE EVENT_SCHEMA = ? \
                   ORDER BY EVENT_NAME";
        let rows = self.metadata_exec(sql, (database,)).await?;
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
        let sql = "SELECT INDEX_NAME, TABLE_NAME, COLUMN_NAME, NON_UNIQUE, \
                          INDEX_TYPE, INDEX_COMMENT \
                   FROM information_schema.STATISTICS \
                   WHERE TABLE_SCHEMA = ? \
                   ORDER BY TABLE_NAME, INDEX_NAME, SEQ_IN_INDEX";
        let rows = self.metadata_exec(sql, (database,)).await?;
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
        let sql = "SELECT tc.CONSTRAINT_NAME, tc.TABLE_NAME, cc.CHECK_CLAUSE \
                   FROM information_schema.TABLE_CONSTRAINTS tc \
                   JOIN information_schema.CHECK_CONSTRAINTS cc \
                     ON tc.CONSTRAINT_SCHEMA = cc.CONSTRAINT_SCHEMA \
                    AND tc.CONSTRAINT_NAME = cc.CONSTRAINT_NAME \
                   WHERE tc.TABLE_SCHEMA = ? AND tc.TABLE_NAME = ? \
                     AND tc.CONSTRAINT_TYPE = 'CHECK' \
                   ORDER BY tc.CONSTRAINT_NAME";
        match self.metadata_exec(sql, (database, table)).await {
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
        let row = self.metadata_query_first(&sql).await?;
        let Some(row) = row else {
            return Ok(format!("CREATE DATABASE {quoted};"));
        };
        let ddl: String = row
            .get(1)
            .unwrap_or_else(|| format!("CREATE DATABASE {quoted};"));
        Ok(ddl)
    }

    async fn table_ddl(&self, database: &str, table: &str) -> CoreResult<String> {
        let qualified = self.engine.quote_qualified(Some(database), table);
        let sql = format!("SHOW CREATE TABLE {qualified}");
        let row = self.metadata_query_first(&sql).await?;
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
        self.ensure_open()?;
        check_read_only(&request.sql, self.read_only)?;
        if cancel.is_cancelled() {
            return Err(CoreError::Cancelled);
        }

        let target_db = match request.database.clone() {
            Some(db) => Some(db),
            None => self.active_db.read().await.clone(),
        };

        let use_tx_conn = !self.auto_commit.load(Ordering::SeqCst)
            || self.in_explicit_tx.load(Ordering::SeqCst)
            || requires_pinned_session(&request.sql);

        if use_tx_conn {
            let allow_retry = self.auto_commit.load(Ordering::SeqCst)
                && !self.in_explicit_tx.load(Ordering::SeqCst);
            let max_attempts = if allow_retry { 2 } else { 1 };
            let mut guard = self.tx_conn.lock().await;
            for attempt in 0..max_attempts {
                let conn = self.ensure_tx_conn(&mut guard).await?;
                let outcome = self
                    .execute_query_on_conn(conn, &request, target_db.as_deref(), &cancel)
                    .await;
                match outcome {
                    ConnExecOutcome::Clean(res) => {
                        if res.is_ok()
                            && let Some(tx_open) = transaction_boundary_transition(&request.sql)
                        {
                            self.in_explicit_tx.store(tx_open, Ordering::SeqCst);
                        }
                        return res;
                    }
                    ConnExecOutcome::Dirty(res) => {
                        let cancelled = cancel.is_cancelled()
                            || matches!(res, Err(CoreError::Cancelled));
                        let retryable = allow_retry
                            && attempt == 0
                            && !cancelled
                            && res.as_ref().is_err_and(CoreError::is_connection_lost);
                        if let Some(dirty_conn) = guard.take() {
                            self.forget_and_discard_conn(dirty_conn, cancelled).await;
                        }
                        self.in_explicit_tx.store(false, Ordering::SeqCst);
                        if retryable {
                            tracing::debug!(
                                "Retrying MySQL query on fresh pinned connection after stale socket"
                            );
                            continue;
                        }
                        return res;
                    }
                }
            }
            unreachable!("MySQL tx_conn retry loop always returns")
        } else {
            for attempt in 0..2 {
                let mut conn = self
                    .acquire_pooled_conn(&self.query_pool, Some(&cancel))
                    .await?;
                let outcome = self
                    .execute_query_on_conn(&mut conn, &request, target_db.as_deref(), &cancel)
                    .await;
                match outcome {
                    ConnExecOutcome::Clean(res) => return res,
                    ConnExecOutcome::Dirty(res) => {
                        let cancelled = cancel.is_cancelled()
                            || matches!(res, Err(CoreError::Cancelled));
                        let retryable = attempt == 0
                            && !cancelled
                            && res.as_ref().is_err_and(CoreError::is_connection_lost);
                        self.forget_and_discard_conn(conn, cancelled).await;
                        if retryable {
                            tracing::debug!(
                                "Retrying MySQL query on fresh pooled connection after stale socket"
                            );
                            continue;
                        }
                        return res;
                    }
                }
            }
            unreachable!("MySQL query_pool retry loop always returns")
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

        let target_db = self.active_db.read().await.clone();
        let (begin_sql, commit_sql, rollback_sql) = if in_existing_tx {
            (
                "SAVEPOINT rbeaver_grid_persist",
                "RELEASE SAVEPOINT rbeaver_grid_persist",
                "ROLLBACK TO SAVEPOINT rbeaver_grid_persist",
            )
        } else {
            ("START TRANSACTION", "COMMIT", "ROLLBACK")
        };

        let mut guard = self.tx_conn.lock().await;
        let conn = self.ensure_tx_conn(&mut guard).await?;

        let begin_req = QueryRequest::new(begin_sql).with_limit(1);
        match self
            .execute_query_on_conn(conn, &begin_req, target_db.as_deref(), &cancel)
            .await
        {
            ConnExecOutcome::Clean(Ok(_)) => {}
            ConnExecOutcome::Clean(Err(e)) => return Err(e),
            ConnExecOutcome::Dirty(res) => {
                if let Some(c) = guard.take() {
                    self.forget_and_discard_conn(c, true).await;
                }
                self.in_explicit_tx.store(false, Ordering::SeqCst);
                return Err(res.err().unwrap_or_else(closed_err));
            }
        }

        let mut total_affected = 0u64;
        for stmt in statements {
            let trimmed = stmt.trim();
            if trimmed.is_empty() {
                continue;
            }
            let req = QueryRequest::new(trimmed).with_limit(1);
            match self
                .execute_query_on_conn(conn, &req, target_db.as_deref(), &cancel)
                .await
            {
                ConnExecOutcome::Clean(Ok(batch)) => {
                    total_affected = total_affected.saturating_add(batch.affected_rows.unwrap_or(0));
                }
                ConnExecOutcome::Clean(Err(err)) => {
                    let rb_req = QueryRequest::new(rollback_sql).with_limit(1);
                    let _ = self
                        .execute_query_on_conn(
                            conn,
                            &rb_req,
                            None,
                            &CancellationToken::new(),
                        )
                        .await;
                    return Err(err);
                }
                ConnExecOutcome::Dirty(res) => {
                    if let Some(c) = guard.take() {
                        self.forget_and_discard_conn(c, true).await;
                    }
                    self.in_explicit_tx.store(false, Ordering::SeqCst);
                    return Err(res.err().unwrap_or_else(closed_err));
                }
            }
        }

        let commit_req = QueryRequest::new(commit_sql).with_limit(1);
        match self
            .execute_query_on_conn(conn, &commit_req, None, &CancellationToken::new())
            .await
        {
            ConnExecOutcome::Clean(Ok(_)) => Ok(total_affected),
            ConnExecOutcome::Clean(Err(e)) => Err(e),
            ConnExecOutcome::Dirty(res) => {
                if let Some(c) = guard.take() {
                    self.forget_and_discard_conn(c, true).await;
                }
                self.in_explicit_tx.store(false, Ordering::SeqCst);
                Err(res.err().unwrap_or_else(closed_err))
            }
        }
    }

    async fn set_auto_commit(&self, enabled: bool) -> CoreResult<()> {
        self.ensure_open()?;
        let val = if enabled { 1 } else { 0 };
        let mut guard = self.tx_conn.lock().await;
        if enabled {
            self.auto_commit.store(true, Ordering::SeqCst);
            self.in_explicit_tx.store(false, Ordering::SeqCst);
            if let Some(conn) = guard.as_mut() {
                if let Err(err) = conn.query_drop(format!("SET autocommit = {val}")).await {
                    if let Some(c) = guard.take() {
                        self.forget_and_discard_conn(c, false).await;
                    }
                    return Err(map_mysql_err(err));
                }
            }
            Ok(())
        } else {
            self.auto_commit.store(false, Ordering::SeqCst);
            let conn = self.ensure_tx_conn(&mut guard).await?;
            if let Err(err) = conn.query_drop(format!("SET autocommit = {val}")).await {
                if let Some(c) = guard.take() {
                    self.forget_and_discard_conn(c, false).await;
                }
                return Err(map_mysql_err(err));
            }
            Ok(())
        }
    }

    async fn commit(&self) -> CoreResult<()> {
        self.ensure_open()?;
        let mut guard = self.tx_conn.lock().await;
        self.in_explicit_tx.store(false, Ordering::SeqCst);
        if let Some(conn) = guard.as_mut() {
            if let Err(err) = conn.query_drop("COMMIT").await {
                if let Some(c) = guard.take() {
                    self.forget_and_discard_conn(c, false).await;
                }
                return Err(map_mysql_err(err));
            }
        }
        Ok(())
    }

    async fn rollback(&self) -> CoreResult<()> {
        self.ensure_open()?;
        let mut guard = self.tx_conn.lock().await;
        self.in_explicit_tx.store(false, Ordering::SeqCst);
        if let Some(conn) = guard.as_mut() {
            if let Err(err) = conn.query_drop("ROLLBACK").await {
                if let Some(c) = guard.take() {
                    self.forget_and_discard_conn(c, false).await;
                }
                return Err(map_mysql_err(err));
            }
        }
        Ok(())
    }
}

fn make_pool_opts(max_conns: usize) -> PoolOpts {
    let constraints = PoolConstraints::new(0, max_conns).expect("valid pool constraints");
    PoolOpts::new()
        .with_constraints(constraints)
        .with_inactive_connection_ttl(POOL_IDLE_TTL)
        .with_reset_connection(false)
}

fn build_opts(
    config: &ConnectionConfig,
    secrets: &ConnectionSecrets,
    host: &str,
    port: u16,
    ssl_opts: Option<SslOpts>,
    pool_opts: Option<PoolOpts>,
) -> Opts {
    let mut builder = OptsBuilder::default()
        .ip_or_hostname(host)
        .tcp_port(port)
        .user(Some(config.username.as_str()))
        .pass(secrets.db_password.as_deref())
        .db_name(config.default_database.as_deref())
        .ssl_opts(ssl_opts)
        .tcp_nodelay(true)
        .tcp_keepalive(Some(TCP_KEEPALIVE_IDLE));
    if let Some(po) = pool_opts {
        builder = builder.pool_opts(po);
    }
    Opts::from(builder)
}

async fn connect_pool_with_tls(
    config: &ConnectionConfig,
    secrets: &ConnectionSecrets,
    host: &str,
    port: u16,
) -> CoreResult<(Pool, Conn, Option<SslOpts>)> {
    let meta_pool_opts = make_pool_opts(METADATA_POOL_MAX);
    match config.tls_mode {
        TlsMode::Disable => {
            let opts = build_opts(config, secrets, host, port, None, Some(meta_pool_opts));
            let pool = Pool::new(opts);
            let conn = connect_initial_conn(&pool).await?;
            Ok((pool, conn, None))
        }
        TlsMode::Prefer => {
            let tls_ssl = SslOpts::default()
                .with_danger_accept_invalid_certs(true)
                .with_danger_skip_domain_validation(true);
            let tls_opts = build_opts(
                config,
                secrets,
                host,
                port,
                Some(tls_ssl.clone()),
                Some(meta_pool_opts.clone()),
            );
            let tls_pool = Pool::new(tls_opts);
            match connect_initial_conn(&tls_pool).await {
                Ok(conn) => Ok((tls_pool, conn, Some(tls_ssl))),
                Err(tls_err) => {
                    tracing::debug!(
                        "MySQL TLS preferred handshake failed ({tls_err}); falling back to plaintext"
                    );
                    let _ = tokio::time::timeout(
                        Duration::from_secs(1),
                        tls_pool.disconnect(),
                    )
                    .await;
                    let plain_opts =
                        build_opts(config, secrets, host, port, None, Some(meta_pool_opts));
                    let plain_pool = Pool::new(plain_opts);
                    let conn = connect_initial_conn(&plain_pool).await?;
                    Ok((plain_pool, conn, None))
                }
            }
        }
        TlsMode::Require => {
            let ssl = SslOpts::default()
                .with_danger_accept_invalid_certs(true)
                .with_danger_skip_domain_validation(true);
            let opts = build_opts(
                config,
                secrets,
                host,
                port,
                Some(ssl.clone()),
                Some(meta_pool_opts),
            );
            let pool = Pool::new(opts);
            let conn = connect_initial_conn(&pool).await?;
            Ok((pool, conn, Some(ssl)))
        }
        TlsMode::VerifyCa => {
            let ssl = SslOpts::default().with_danger_skip_domain_validation(true);
            let opts = build_opts(
                config,
                secrets,
                host,
                port,
                Some(ssl.clone()),
                Some(meta_pool_opts),
            );
            let pool = Pool::new(opts);
            let conn = connect_initial_conn(&pool).await?;
            Ok((pool, conn, Some(ssl)))
        }
        TlsMode::VerifyFull => {
            let ssl = SslOpts::default();
            let opts = build_opts(
                config,
                secrets,
                host,
                port,
                Some(ssl.clone()),
                Some(meta_pool_opts),
            );
            let pool = Pool::new(opts);
            let conn = connect_initial_conn(&pool).await?;
            Ok((pool, conn, Some(ssl)))
        }
    }
}

async fn connect_initial_conn(pool: &Pool) -> CoreResult<Conn> {
    match tokio::time::timeout(CONNECT_ACQUIRE_TIMEOUT, pool.get_conn()).await {
        Ok(Ok(conn)) => Ok(conn),
        Ok(Err(err)) => Err(map_mysql_connect_err(err)),
        Err(_) => Err(CoreError::ConnectionFailed(format!(
            "MySQL connection timed out after {}s",
            CONNECT_ACQUIRE_TIMEOUT.as_secs()
        ))),
    }
}

async fn send_kill_query(control_opts: Opts, target_conn_id: u32) {
    let _ = tokio::time::timeout(Duration::from_secs(3), async move {
        if let Ok(mut ctrl) = Conn::new(control_opts).await {
            let _ = ctrl.query_drop(format!("KILL QUERY {target_conn_id}")).await;
            let _ = ctrl.disconnect().await;
        }
    })
    .await;
}

/// Immediately evicts a dirty/cancelled/timed-out connection without blocking the caller
/// or letting `mysql_async`'s pool recycler drain millions of remaining rows.
fn discard_dirty_conn(conn: Conn, conn_id: u32, control_opts: Opts, send_kill: bool) {
    tokio::spawn(async move {
        if send_kill {
            send_kill_query(control_opts, conn_id).await;
        }
        // `Conn::disconnect` marks `inner.disconnected = true` before writing `COM_QUIT`,
        // so even if the timeout fires, the pool recycler immediately discards this slot.
        let _ = tokio::time::timeout(DISCONNECT_TIMEOUT, conn.disconnect()).await;
    });
}

fn is_mysql_conn_lost_code(code: u16) -> bool {
    // 2006: MySQL server has gone away
    // 2013: Lost connection to MySQL server during query
    // 4031: The client was disconnected by the server because of inactivity
    matches!(code, 2006 | 2013 | 4031)
}

fn is_retryable_mysql_err(err: &mysql_async::Error) -> bool {
    match err {
        mysql_async::Error::Io(_) | mysql_async::Error::Driver(_) => true,
        mysql_async::Error::Server(srv) => is_mysql_conn_lost_code(srv.code),
        _ => false,
    }
}

fn is_fatal_mysql_err(err: &mysql_async::Error) -> bool {
    err.is_fatal()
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
            if is_mysql_conn_lost_code(srv.code) {
                return CoreError::ConnectionClosed(srv.message);
            }
            CoreError::QueryFailed {
                message: srv.message,
                code: Some(srv.code.to_string()),
                sql_state: Some(srv.state),
            }
        }
        mysql_async::Error::Io(_) | mysql_async::Error::Driver(_) => {
            CoreError::ConnectionClosed(err.to_string())
        }
        other => CoreError::QueryFailed {
            message: other.to_string(),
            code: None,
            sql_state: None,
        },
    }
}

fn map_mysql_err_with_flag(err: &mysql_async::Error) -> CoreError {
    match err {
        mysql_async::Error::Server(srv) => {
            if srv.code == 1317 {
                return CoreError::Cancelled;
            }
            if is_mysql_conn_lost_code(srv.code) {
                return CoreError::ConnectionClosed(srv.message.clone());
            }
            CoreError::QueryFailed {
                message: srv.message.clone(),
                code: Some(srv.code.to_string()),
                sql_state: Some(srv.state.clone()),
            }
        }
        mysql_async::Error::Io(_) | mysql_async::Error::Driver(_) => {
            CoreError::ConnectionClosed(err.to_string())
        }
        other => CoreError::QueryFailed {
            message: other.to_string(),
            code: None,
            sql_state: None,
        },
    }
}
