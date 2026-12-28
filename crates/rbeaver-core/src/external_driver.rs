//! Hybrid out-of-process external driver foundation for RBeaver.
//!
//! Enables heavy or specialized database engines (MSSQL, Oracle, ClickHouse, DuckDB, etc.)
//! to be downloaded on demand and executed in an isolated worker process while presenting
//! the exact same [`DatabaseDriver`] and [`DatabaseSession`] traits used by built-in drivers.
//!
//! Default wire protocol: newline-delimited **JSON-RPC 2.0 over stdio** with columnar
//! batch encoding ([`RpcBatchPayload`]). The transport trait ([`ExternalDriverTransport`])
//! also leaves a clean seam for future Apache ADBC / Arrow IPC / Flight SQL adapters.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use bytes::Bytes;
use compact_str::CompactString;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::config::{ConnectionConfig, ConnectionSecrets, EngineKind};
use crate::driver::{DatabaseDriver, DatabaseSession, QueryRequest};
use crate::error::{CoreError, CoreResult};
use crate::metadata::{
    CheckConstraintInfo, ColumnDefinition, DatabaseInfo, EventInfo, ForeignKeyInfo, IndexInfo,
    RoutineInfo, SequenceInfo, TableInfo, TriggerInfo, ViewInfo,
};
use crate::result::{ColumnBuffer, ColumnMeta, ResultBatch};

/// Wire transport protocol spoken by an external driver plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalTransportKind {
    /// Newline-delimited JSON-RPC 2.0 over child process stdin/stdout.
    StdioJsonRpc,
    /// Future Apache ADBC native shared library adapter.
    AdbcNative,
    /// Future Apache Arrow Flight SQL gRPC endpoint.
    ArrowFlightSql,
}

/// Platform-specific downloadable driver artifact metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlatformDownload {
    pub url: String,
    pub sha256: String,
    #[serde(default)]
    pub archive_format: Option<String>,
}

/// Feature capability flags declared by an external driver manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriverCapabilities {
    #[serde(default = "default_true")]
    pub supports_transactions: bool,
    #[serde(default = "default_true")]
    pub supports_cancel: bool,
    #[serde(default = "default_true")]
    pub supports_explain: bool,
    #[serde(default = "default_true")]
    pub supports_schemas: bool,
    #[serde(default = "default_true")]
    pub supports_ssh_tunnel: bool,
}

const fn default_true() -> bool {
    true
}

impl Default for DriverCapabilities {
    fn default() -> Self {
        Self {
            supports_transactions: true,
            supports_cancel: true,
            supports_explain: true,
            supports_schemas: true,
            supports_ssh_tunnel: true,
        }
    }
}

/// Manifest entry describing one downloadable external database driver.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalDriverManifest {
    /// Unique plugin identifier (e.g., `"rbeaver-driver-duckdb"`).
    pub id: String,
    /// Human-readable display name (e.g., `"DuckDB (External)"`).
    pub name: String,
    /// Engine slug used for UI/routing (e.g., `"mssql"`, `"oracle"`, `"clickhouse"`, `"duckdb"`).
    pub engine_id: String,
    /// Semantic version string (e.g., `"0.1.0"`).
    pub version: String,
    /// Nearest built-in SQL dialect used for identifier quoting, completion, and DDL fallback.
    pub dialect_compat: EngineKind,
    /// Communication transport used to talk to the out-of-process driver.
    pub transport: ExternalTransportKind,
    /// Default TCP port (0 for embedded engines like DuckDB).
    #[serde(default)]
    pub default_port: u16,
    /// Executable filename or relative path inside the driver installation directory.
    pub executable: String,
    /// Optional command-line arguments passed when launching the driver worker.
    #[serde(default)]
    pub args: Vec<String>,
    /// Per-target download descriptors keyed by target triple (e.g., `"x86_64-pc-windows-msvc"`).
    #[serde(default)]
    pub platforms: BTreeMap<String, PlatformDownload>,
    /// Declared driver capability flags.
    #[serde(default)]
    pub capabilities: DriverCapabilities,
}

/// Root JSON schema for `drivers.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriverRegistryManifest {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub drivers: Vec<ExternalDriverManifest>,
}

const fn default_schema_version() -> u32 {
    1
}

/// Registry loader, validator, and lookup helper for external driver manifests (`drivers.json`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriverRegistry {
    manifest: DriverRegistryManifest,
}

impl DriverRegistry {
    pub fn new(manifest: DriverRegistryManifest) -> Self {
        Self { manifest }
    }

    pub fn from_json_str(json_str: &str) -> CoreResult<Self> {
        let manifest: DriverRegistryManifest = serde_json::from_str(json_str)
            .map_err(|e| CoreError::InvalidConfig(format!("invalid drivers.json: {e}")))?;
        Ok(Self { manifest })
    }

    pub fn load_from_file(path: &Path) -> CoreResult<Self> {
        let content = std::fs::read_to_string(path).map_err(|e| {
            CoreError::Io(format!("failed to read driver registry {}: {e}", path.display()))
        })?;
        Self::from_json_str(&content)
    }

    pub fn to_json_pretty(&self) -> CoreResult<String> {
        serde_json::to_string_pretty(&self.manifest)
            .map_err(|e| CoreError::Other(format!("failed to serialize drivers.json: {e}")))
    }

    pub fn save_to_file(&self, path: &Path) -> CoreResult<()> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| CoreError::Io(e.to_string()))?;
        }
        let json = self.to_json_pretty()?;
        std::fs::write(path, json).map_err(|e| CoreError::Io(e.to_string()))
    }

    pub fn schema_version(&self) -> u32 {
        self.manifest.schema_version
    }

    pub fn drivers(&self) -> &[ExternalDriverManifest] {
        &self.manifest.drivers
    }

    pub fn find_by_id(&self, id: &str) -> Option<&ExternalDriverManifest> {
        self.manifest.drivers.iter().find(|d| d.id == id)
    }

    pub fn find_by_engine_id(&self, engine_id: &str) -> Option<&ExternalDriverManifest> {
        self.manifest
            .drivers
            .iter()
            .find(|d| d.engine_id.eq_ignore_ascii_case(engine_id))
    }

    /// Validates schema version, required fields, and unique driver IDs.
    pub fn validate(&self) -> CoreResult<()> {
        if self.manifest.schema_version == 0 {
            return Err(CoreError::InvalidConfig(
                "drivers.json schema_version must be >= 1".to_string(),
            ));
        }
        let mut seen_ids = std::collections::HashSet::new();
        for driver in &self.manifest.drivers {
            if driver.id.trim().is_empty() {
                return Err(CoreError::InvalidConfig(
                    "external driver manifest id cannot be empty".to_string(),
                ));
            }
            if !seen_ids.insert(driver.id.as_str()) {
                return Err(CoreError::InvalidConfig(format!(
                    "duplicate external driver id '{}'",
                    driver.id
                )));
            }
            if driver.engine_id.trim().is_empty() {
                return Err(CoreError::InvalidConfig(format!(
                    "driver '{}' engine_id cannot be empty",
                    driver.id
                )));
            }
            if driver.executable.trim().is_empty() {
                return Err(CoreError::InvalidConfig(format!(
                    "driver '{}' executable cannot be empty",
                    driver.id
                )));
            }
            for (platform, dl) in &driver.platforms {
                if !dl.url.starts_with("https://") && !dl.url.starts_with("http://") {
                    return Err(CoreError::InvalidConfig(format!(
                        "driver '{}' platform '{}' download URL must be http(s)",
                        driver.id, platform
                    )));
                }
                if dl.sha256.len() != 64 || !dl.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(CoreError::InvalidConfig(format!(
                        "driver '{}' platform '{}' sha256 must be 64 hex characters",
                        driver.id, platform
                    )));
                }
            }
        }
        Ok(())
    }

    /// Resolves the expected local executable path under `drivers_dir/<id>/<version>/<executable>`.
    pub fn resolve_executable_path(&self, driver_id: &str, drivers_dir: &Path) -> Option<PathBuf> {
        let driver = self.find_by_id(driver_id)?;
        Some(
            drivers_dir
                .join(&driver.id)
                .join(&driver.version)
                .join(&driver.executable),
        )
    }
}

// ---------------------------------------------------------------------------
// Stdio JSON-RPC 2.0 Wire Contract
// ---------------------------------------------------------------------------

/// JSON-RPC 2.0 request envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcRequest {
    pub jsonrpc: String,
    pub id: u64,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

impl RpcRequest {
    pub fn new(id: u64, method: impl Into<String>, params: Value) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            id,
            method: method.into(),
            params,
        }
    }
}

/// JSON-RPC 2.0 error payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// JSON-RPC 2.0 response envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcResponse {
    pub jsonrpc: String,
    pub id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

impl RpcResponse {
    pub fn ok(id: u64, result: Value) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: u64, code: i64, message: impl Into<String>) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            id,
            result: None,
            error: Some(RpcError {
                code,
                message: message.into(),
                data: None,
            }),
        }
    }
}

/// Columnar wire encoding matching [`ColumnBuffer`] without falling back to row-wise JSON objects.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "values", rename_all = "snake_case")]
pub enum RpcColumnData {
    Bool(Vec<Option<bool>>),
    Int(Vec<Option<i64>>),
    Float(Vec<Option<f64>>),
    Text(Vec<Option<CompactString>>),
    BytesBase64(Vec<Option<String>>),
}

/// Columnar result batch payload exchanged over JSON-RPC 2.0.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcBatchPayload {
    pub columns: Vec<ColumnMeta>,
    pub buffers: Vec<RpcColumnData>,
    pub row_count: usize,
    #[serde(default)]
    pub has_more: bool,
    #[serde(default)]
    pub affected_rows: Option<u64>,
    #[serde(default)]
    pub execution_time_ms: u64,
    #[serde(default)]
    pub fetch_time_ms: u64,
    #[serde(default)]
    pub message: Option<String>,
}

impl RpcBatchPayload {
    pub fn from_result_batch(batch: &ResultBatch) -> Self {
        let buffers = batch
            .buffers
            .iter()
            .map(|buf| match buf {
                ColumnBuffer::Bool(v) => RpcColumnData::Bool(v.clone()),
                ColumnBuffer::Int(v) => RpcColumnData::Int(v.clone()),
                ColumnBuffer::Float(v) => RpcColumnData::Float(v.clone()),
                ColumnBuffer::Text(v) => RpcColumnData::Text(v.clone()),
                ColumnBuffer::Bytes(v) => RpcColumnData::BytesBase64(
                    v.iter()
                        .map(|opt| opt.as_ref().map(|b| base64_encode(b)))
                        .collect(),
                ),
            })
            .collect();
        Self {
            columns: batch.columns.clone(),
            buffers,
            row_count: batch.row_count,
            has_more: batch.has_more,
            affected_rows: batch.affected_rows,
            execution_time_ms: batch.execution_time_ms,
            fetch_time_ms: batch.fetch_time_ms,
            message: batch.message.clone(),
        }
    }

    pub fn into_result_batch(self) -> CoreResult<ResultBatch> {
        if self.columns.len() != self.buffers.len() {
            return Err(CoreError::BufferMismatch(format!(
                "external driver batch column/buffer mismatch: {} columns vs {} buffers",
                self.columns.len(),
                self.buffers.len()
            )));
        }
        let mut buffers = Vec::with_capacity(self.buffers.len());
        for col in self.buffers {
            let buf = match col {
                RpcColumnData::Bool(v) => ColumnBuffer::Bool(v),
                RpcColumnData::Int(v) => ColumnBuffer::Int(v),
                RpcColumnData::Float(v) => ColumnBuffer::Float(v),
                RpcColumnData::Text(v) => ColumnBuffer::Text(v),
                RpcColumnData::BytesBase64(v) => {
                    let mut out = Vec::with_capacity(v.len());
                    for item in v {
                        match item {
                            None => out.push(None),
                            Some(encoded) => out.push(Some(Bytes::from(base64_decode(&encoded)?))),
                        }
                    }
                    ColumnBuffer::Bytes(out)
                }
            };
            buffers.push(buf);
        }
        for buf in &buffers {
            if buf.len() != self.row_count {
                return Err(CoreError::BufferMismatch(format!(
                    "external driver buffer length {} != row_count {}",
                    buf.len(),
                    self.row_count
                )));
            }
        }
        let mut batch = ResultBatch {
            columns: self.columns,
            buffers,
            row_count: self.row_count,
            has_more: self.has_more,
            affected_rows: self.affected_rows,
            execution_time_ms: self.execution_time_ms,
            fetch_time_ms: self.fetch_time_ms,
            message: self.message,
        };
        batch.shrink_to_fit();
        Ok(batch)
    }
}

// ---------------------------------------------------------------------------
// Transport Abstraction & Stdio JSON-RPC 2.0 Implementation
// ---------------------------------------------------------------------------

/// Async RPC transport between RBeaver and an out-of-process external driver worker.
#[async_trait]
pub trait ExternalDriverTransport: Send + Sync {
    async fn call(&self, method: &str, params: Value) -> CoreResult<Value>;

    async fn notify(&self, method: &str, params: Value) -> CoreResult<()>;

    async fn shutdown(&self) -> CoreResult<()>;
}

struct StdioProcessState {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

/// Out-of-process child-process transport using newline-delimited JSON-RPC 2.0 on stdio.
pub struct StdioJsonRpcTransport {
    next_id: AtomicU64,
    io: Mutex<Option<StdioProcessState>>,
}

impl StdioJsonRpcTransport {
    /// Spawns an external driver executable with piped stdin/stdout and `kill_on_drop(true)`.
    pub fn spawn(executable: &Path, args: &[String]) -> CoreResult<Self> {
        let mut cmd = Command::new(executable);
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let mut child = cmd.spawn().map_err(|e| {
            CoreError::Io(format!(
                "failed to spawn external driver '{}': {e}",
                executable.display()
            ))
        })?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| CoreError::Io("external driver stdin pipe unavailable".to_string()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| CoreError::Io("external driver stdout pipe unavailable".to_string()))?;
        Ok(Self {
            next_id: AtomicU64::new(1),
            io: Mutex::new(Some(StdioProcessState {
                child,
                stdin,
                stdout: BufReader::new(stdout),
            })),
        })
    }
}

#[async_trait]
impl ExternalDriverTransport for StdioJsonRpcTransport {
    async fn call(&self, method: &str, params: Value) -> CoreResult<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let req = RpcRequest::new(id, method, params);
        let mut payload = serde_json::to_vec(&req)
            .map_err(|e| CoreError::Other(format!("rpc encode error: {e}")))?;
        payload.push(b'\n');

        let mut guard = self.io.lock().await;
        let state = guard.as_mut().ok_or_else(|| {
            CoreError::ConnectionFailed("external driver process closed".to_string())
        })?;

        state
            .stdin
            .write_all(&payload)
            .await
            .map_err(|e| CoreError::Io(format!("rpc write error: {e}")))?;
        state
            .stdin
            .flush()
            .await
            .map_err(|e| CoreError::Io(format!("rpc flush error: {e}")))?;

        let mut line = String::new();
        let n = state
            .stdout
            .read_line(&mut line)
            .await
            .map_err(|e| CoreError::Io(format!("rpc read error: {e}")))?;
        if n == 0 {
            return Err(CoreError::ConnectionFailed(
                "external driver closed stdout unexpectedly".to_string(),
            ));
        }

        let resp: RpcResponse = serde_json::from_str(&line)
            .map_err(|e| CoreError::Other(format!("rpc decode error: {e}")))?;
        if let Some(err) = resp.error {
            return Err(CoreError::QueryFailed {
                message: err.message,
                code: Some(err.code.to_string()),
                sql_state: None,
            });
        }
        Ok(resp.result.unwrap_or(Value::Null))
    }

    async fn notify(&self, method: &str, params: Value) -> CoreResult<()> {
        let notification = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        let mut payload = serde_json::to_vec(&notification)
            .map_err(|e| CoreError::Other(format!("rpc notify encode error: {e}")))?;
        payload.push(b'\n');

        let mut guard = self.io.lock().await;
        if let Some(state) = guard.as_mut() {
            state
                .stdin
                .write_all(&payload)
                .await
                .map_err(|e| CoreError::Io(format!("rpc notify write error: {e}")))?;
            state
                .stdin
                .flush()
                .await
                .map_err(|e| CoreError::Io(format!("rpc notify flush error: {e}")))?;
        }
        Ok(())
    }

    async fn shutdown(&self) -> CoreResult<()> {
        let mut guard = self.io.lock().await;
        if let Some(mut state) = guard.take() {
            let _ = state.stdin.shutdown().await;
            let _ = state.child.kill().await;
            let _ = state.child.wait().await;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// DatabaseDriver & DatabaseSession Adapters
// ---------------------------------------------------------------------------

pub type TransportFactory =
    Arc<dyn Fn(&ExternalDriverManifest) -> CoreResult<Arc<dyn ExternalDriverTransport>> + Send + Sync>;

/// Implements [`DatabaseDriver`] by delegating to an out-of-process worker via [`ExternalDriverTransport`].
pub struct ExternalDriverAdapter {
    manifest: ExternalDriverManifest,
    transport_factory: TransportFactory,
}

impl ExternalDriverAdapter {
    /// Creates an adapter that spawns the manifest's executable under `drivers_dir` via stdio JSON-RPC.
    pub fn new(manifest: ExternalDriverManifest, drivers_dir: PathBuf) -> Self {
        let factory: TransportFactory = Arc::new(move |m: &ExternalDriverManifest| {
            let exe = drivers_dir.join(&m.id).join(&m.version).join(&m.executable);
            let transport = StdioJsonRpcTransport::spawn(&exe, &m.args)?;
            Ok(Arc::new(transport))
        });
        Self {
            manifest,
            transport_factory: factory,
        }
    }

    /// Creates an adapter with a custom transport factory (used by tests or future ADBC/Flight SQL transports).
    pub fn with_transport_factory(
        manifest: ExternalDriverManifest,
        transport_factory: TransportFactory,
    ) -> Self {
        Self {
            manifest,
            transport_factory,
        }
    }

    pub fn manifest(&self) -> &ExternalDriverManifest {
        &self.manifest
    }
}

fn connect_params(config: &ConnectionConfig, secrets: &ConnectionSecrets) -> Value {
    json!({
        "config": config,
        "secrets": {
            "db_password": secrets.db_password,
            "ssh_password": secrets.ssh_password,
            "ssh_key_passphrase": secrets.ssh_key_passphrase,
        }
    })
}

#[async_trait]
impl DatabaseDriver for ExternalDriverAdapter {
    fn engine(&self) -> EngineKind {
        self.manifest.dialect_compat
    }

    async fn connect(
        &self,
        config: &ConnectionConfig,
        secrets: &ConnectionSecrets,
    ) -> CoreResult<Box<dyn DatabaseSession>> {
        let transport = (self.transport_factory)(&self.manifest)?;
        let resp = transport
            .call("session.connect", connect_params(config, secrets))
            .await?;
        let session_id = resp
            .get("session_id")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                CoreError::Other("external driver missing session_id".to_string())
            })?
            .to_string();
        let server_version = resp
            .get("server_version")
            .and_then(Value::as_str)
            .unwrap_or(&self.manifest.version)
            .to_string();

        Ok(Box::new(ExternalSessionAdapter {
            manifest: self.manifest.clone(),
            session_id,
            server_version,
            transport,
        }))
    }

    async fn test_connection(
        &self,
        config: &ConnectionConfig,
        secrets: &ConnectionSecrets,
    ) -> CoreResult<String> {
        let transport = (self.transport_factory)(&self.manifest)?;
        let result = transport
            .call("driver.test_connection", connect_params(config, secrets))
            .await;
        let _ = transport.shutdown().await;
        let val = result?;
        val.get("server_version")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
            .or_else(|| val.as_str().map(ToOwned::to_owned))
            .ok_or_else(|| {
                CoreError::Other(
                    "external driver test_connection missing server_version".to_string(),
                )
            })
    }
}

/// Active [`DatabaseSession`] backed by an out-of-process external driver worker.
pub struct ExternalSessionAdapter {
    manifest: ExternalDriverManifest,
    session_id: String,
    server_version: String,
    transport: Arc<dyn ExternalDriverTransport>,
}

impl ExternalSessionAdapter {
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn manifest(&self) -> &ExternalDriverManifest {
        &self.manifest
    }

    async fn call_typed<T: for<'de> Deserialize<'de>>(
        &self,
        method: &str,
        params: Value,
    ) -> CoreResult<T> {
        let val = self.transport.call(method, params).await?;
        serde_json::from_value(val).map_err(|e| {
            CoreError::Other(format!("external driver '{method}' decode failed: {e}"))
        })
    }
}

#[async_trait]
impl DatabaseSession for ExternalSessionAdapter {
    fn engine(&self) -> EngineKind {
        self.manifest.dialect_compat
    }

    fn server_version(&self) -> &str {
        &self.server_version
    }

    async fn ping(&self) -> CoreResult<()> {
        let _ = self
            .transport
            .call("session.ping", json!({ "session_id": self.session_id }))
            .await?;
        Ok(())
    }

    async fn close(&self) -> CoreResult<()> {
        let _ = self
            .transport
            .call("session.close", json!({ "session_id": self.session_id }))
            .await;
        self.transport.shutdown().await
    }

    async fn active_database(&self) -> CoreResult<Option<String>> {
        self.call_typed(
            "session.active_database",
            json!({ "session_id": self.session_id }),
        )
        .await
    }

    async fn set_active_database(&self, database: &str) -> CoreResult<()> {
        let _ = self
            .transport
            .call(
                "session.set_active_database",
                json!({ "session_id": self.session_id, "database": database }),
            )
            .await?;
        Ok(())
    }

    async fn list_databases(&self) -> CoreResult<Vec<DatabaseInfo>> {
        self.call_typed(
            "metadata.list_databases",
            json!({ "session_id": self.session_id }),
        )
        .await
    }

    async fn list_schemas(&self, database: &str) -> CoreResult<Vec<String>> {
        if !self.manifest.capabilities.supports_schemas {
            return Ok(Vec::new());
        }
        self.call_typed(
            "metadata.list_schemas",
            json!({ "session_id": self.session_id, "database": database }),
        )
        .await
    }

    async fn list_tables(&self, database: &str) -> CoreResult<Vec<TableInfo>> {
        self.call_typed(
            "metadata.list_tables",
            json!({ "session_id": self.session_id, "database": database }),
        )
        .await
    }

    async fn list_views(&self, database: &str) -> CoreResult<Vec<ViewInfo>> {
        self.call_typed(
            "metadata.list_views",
            json!({ "session_id": self.session_id, "database": database }),
        )
        .await
    }

    async fn list_columns(&self, database: &str, table: &str) -> CoreResult<Vec<ColumnDefinition>> {
        self.call_typed(
            "metadata.list_columns",
            json!({ "session_id": self.session_id, "database": database, "table": table }),
        )
        .await
    }

    async fn list_indexes(&self, database: &str, table: &str) -> CoreResult<Vec<IndexInfo>> {
        self.call_typed(
            "metadata.list_indexes",
            json!({ "session_id": self.session_id, "database": database, "table": table }),
        )
        .await
    }

    async fn list_database_indexes(&self, database: &str) -> CoreResult<Vec<IndexInfo>> {
        self.call_typed(
            "metadata.list_database_indexes",
            json!({ "session_id": self.session_id, "database": database }),
        )
        .await
    }

    async fn list_foreign_keys(
        &self,
        database: &str,
        table: &str,
    ) -> CoreResult<Vec<ForeignKeyInfo>> {
        self.call_typed(
            "metadata.list_foreign_keys",
            json!({ "session_id": self.session_id, "database": database, "table": table }),
        )
        .await
    }

    async fn list_check_constraints(
        &self,
        database: &str,
        table: &str,
    ) -> CoreResult<Vec<CheckConstraintInfo>> {
        self.call_typed(
            "metadata.list_check_constraints",
            json!({ "session_id": self.session_id, "database": database, "table": table }),
        )
        .await
    }

    async fn list_triggers(
        &self,
        database: &str,
        table: Option<&str>,
    ) -> CoreResult<Vec<TriggerInfo>> {
        self.call_typed(
            "metadata.list_triggers",
            json!({ "session_id": self.session_id, "database": database, "table": table }),
        )
        .await
    }

    async fn list_routines(&self, database: &str) -> CoreResult<Vec<RoutineInfo>> {
        self.call_typed(
            "metadata.list_routines",
            json!({ "session_id": self.session_id, "database": database }),
        )
        .await
    }

    async fn list_sequences(&self, database: &str) -> CoreResult<Vec<SequenceInfo>> {
        self.call_typed(
            "metadata.list_sequences",
            json!({ "session_id": self.session_id, "database": database }),
        )
        .await
    }

    async fn list_events(&self, database: &str) -> CoreResult<Vec<EventInfo>> {
        self.call_typed(
            "metadata.list_events",
            json!({ "session_id": self.session_id, "database": database }),
        )
        .await
    }

    async fn database_ddl(&self, database: &str) -> CoreResult<String> {
        self.call_typed(
            "metadata.database_ddl",
            json!({ "session_id": self.session_id, "database": database }),
        )
        .await
    }

    async fn table_ddl(&self, database: &str, table: &str) -> CoreResult<String> {
        self.call_typed(
            "metadata.table_ddl",
            json!({ "session_id": self.session_id, "database": database, "table": table }),
        )
        .await
    }

    async fn execute_query(
        &self,
        request: QueryRequest,
        cancel: CancellationToken,
    ) -> CoreResult<ResultBatch> {
        let params = json!({
            "session_id": self.session_id,
            "sql": request.sql,
            "fetch_limit": request.fetch_limit,
            "offset": request.offset,
        });
        let call_fut = self.transport.call("query.execute", params);
        tokio::select! {
            res = call_fut => {
                let payload: RpcBatchPayload = serde_json::from_value(res?).map_err(|e| {
                    CoreError::Other(format!("query.execute batch decode failed: {e}"))
                })?;
                payload.into_result_batch()
            }
            () = cancel.cancelled() => {
                if self.manifest.capabilities.supports_cancel {
                    let _ = self.transport.notify(
                        "query.cancel",
                        json!({ "session_id": self.session_id }),
                    ).await;
                }
                Err(CoreError::Cancelled)
            }
        }
    }

    async fn set_auto_commit(&self, enabled: bool) -> CoreResult<()> {
        let _ = self
            .transport
            .call(
                "tx.set_auto_commit",
                json!({ "session_id": self.session_id, "enabled": enabled }),
            )
            .await?;
        Ok(())
    }

    async fn commit(&self) -> CoreResult<()> {
        let _ = self
            .transport
            .call("tx.commit", json!({ "session_id": self.session_id }))
            .await?;
        Ok(())
    }

    async fn rollback(&self) -> CoreResult<()> {
        let _ = self
            .transport
            .call("tx.rollback", json!({ "session_id": self.session_id }))
            .await?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Minimal Zero-Dependency Base64 Codec for Binary Columns
// ---------------------------------------------------------------------------

const B64_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64_TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(B64_TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(B64_TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(B64_TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn b64_val(byte: u8) -> Option<u32> {
    match byte {
        b'A'..=b'Z' => Some((byte - b'A') as u32),
        b'a'..=b'z' => Some((byte - b'a' + 26) as u32),
        b'0'..=b'9' => Some((byte - b'0' + 52) as u32),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn base64_decode(input: &str) -> CoreResult<Vec<u8>> {
    let bytes: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    if bytes.len() % 4 != 0 {
        return Err(CoreError::Other(
            "invalid base64 length in external driver payload".to_string(),
        ));
    }
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    for chunk in bytes.chunks_exact(4) {
        let a = b64_val(chunk[0]).ok_or_else(|| {
            CoreError::Other("invalid base64 character in payload".to_string())
        })?;
        let b = b64_val(chunk[1]).ok_or_else(|| {
            CoreError::Other("invalid base64 character in payload".to_string())
        })?;
        let c_pad = chunk[2] == b'=';
        let d_pad = chunk[3] == b'=';
        let c = if c_pad {
            0
        } else {
            b64_val(chunk[2]).ok_or_else(|| {
                CoreError::Other("invalid base64 character in payload".to_string())
            })?
        };
        let d = if d_pad {
            0
        } else {
            b64_val(chunk[3]).ok_or_else(|| {
                CoreError::Other("invalid base64 character in payload".to_string())
            })?
        };
        let triple = (a << 18) | (b << 12) | (c << 6) | d;
        out.push(((triple >> 16) & 0xFF) as u8);
        if !c_pad {
            out.push(((triple >> 8) & 0xFF) as u8);
        }
        if !d_pad {
            out.push((triple & 0xFF) as u8);
        }
    }
    Ok(out)
}
