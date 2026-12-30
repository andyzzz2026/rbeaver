//! Central application state, driver registry, local storage bridge,
//! and session lifecycle management for RBeaver.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};
use std::time::Instant;

use chrono::{Local, Utc};
use gpui_kit::component::theme::ThemeMode;
use gpui_kit::*;
use rbeaver_core::{
    ConnectionConfig, ConnectionSecrets, CoreError, DatabaseDriver, DatabaseInfo, DatabaseSession,
    EngineKind, EnvironmentTag, KeywordCaseMode, MetadataCatalogCache, TransactionMode,
    TransactionState,
};
use rbeaver_driver_mysql::MySqlDriver;
use rbeaver_driver_postgres::PostgresDriver;
use rbeaver_storage::{KeyringSecretStore, LocalStore, SecretStore};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::pipeline::{
    OperationTracker, PipelineEvent, ReconnectCoordinator, RetryPolicy, adaptive_timer_interval,
    run_db_op_in_state,
};
use crate::sql_editor::SqlEditorPanel;
use crate::tokio_bridge::TokioBridge;

/// Follow-up action to run after resolving an uncommitted transaction prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingTxnAction {
    Disconnect,
    SwitchToAutoCommit,
}

/// Mode for opening the Connection Manager dialog.
#[derive(Debug, Clone)]
pub enum ConnectionDialogMode {
    Create,
    Edit(ConnectionConfig),
    Duplicate(ConnectionConfig),
}

/// Events emitted by [`AppState`] so the Shell, Toolbar, Status Bar, and Navigator stay in sync.
#[derive(Debug, Clone)]
pub enum AppStateEvent {
    ConnectionsChanged,
    SessionConnected {
        connection_id: Uuid,
        databases: Vec<DatabaseInfo>,
    },
    SessionDisconnected(Uuid),
    SessionError {
        connection_id: Uuid,
        message: String,
    },
    ActiveSelectionChanged,
    StatusUpdated,
    OpenConnectionDialog(ConnectionDialogMode),
    RequestDeleteConnection(Uuid),
    OpenSqlEditor {
        connection_id: Option<Uuid>,
        database: Option<String>,
    },
    OpenObjectViewer {
        connection_id: Uuid,
        database: String,
        schema: Option<String>,
        object_name: Option<String>,
    },
    SchemaMetadataChanged {
        connection_id: Uuid,
        database: String,
        table: String,
    },
    ConfirmUncommittedTransaction {
        connection_id: Uuid,
        action: PendingTxnAction,
    },
    PromptUncommittedOnTabClose {
        connection_id: Uuid,
        panel: Entity<SqlEditorPanel>,
    },
}

/// Live database session metadata and handle.
pub struct ActiveSession {
    pub session: Arc<dyn DatabaseSession>,
    pub server_version: String,
    pub latency_ms: u64,
    pub active_database: Option<String>,
    pub txn: TransactionState,
    pub databases: Vec<DatabaseInfo>,
}

impl ActiveSession {
    pub const fn auto_commit(&self) -> bool {
        self.txn.is_auto_commit()
    }
}

/// Central GPUI entity holding saved connection profiles, active sessions, and status info.
pub struct AppState {
    pub connections: Vec<ConnectionConfig>,
    pub sessions: HashMap<Uuid, ActiveSession>,
    pub connecting: HashSet<Uuid>,
    pub active_connection_id: Option<Uuid>,
    pub status_message: SharedString,
    pub last_latency_ms: Option<u64>,
    /// Live foreground DB operations displayed in the bottom status bar.
    pub operations: OperationTracker,
    timer_running: bool,
    /// Shared per-connection coalesced reconnect coordinator and session registry.
    pub pipeline_coordinator: Arc<ReconnectCoordinator>,
    pipeline_rx: Option<mpsc::UnboundedReceiver<PipelineEvent>>,
    /// Shared per-connection lazy LRU metadata cache for SQL IntelliSense.
    pub catalog_cache: Arc<RwLock<MetadataCatalogCache>>,
    /// Global user preference for SQL keyword casing in autocomplete.
    pub completion_case_mode: KeywordCaseMode,
    /// Current UI appearance mode (defaults to Light Mode).
    pub theme_mode: ThemeMode,
}

impl EventEmitter<AppStateEvent> for AppState {}

impl AppState {
    pub fn new() -> Self {
        let (coordinator, rx) = ReconnectCoordinator::new();
        Self {
            connections: Vec::new(),
            sessions: HashMap::new(),
            connecting: HashSet::new(),
            active_connection_id: None,
            status_message: "Ready".into(),
            last_latency_ms: None,
            operations: OperationTracker::new(),
            timer_running: false,
            pipeline_coordinator: Arc::new(coordinator),
            pipeline_rx: Some(rx),
            catalog_cache: Arc::new(RwLock::new(MetadataCatalogCache::default())),
            completion_case_mode: KeywordCaseMode::MatchTyped,
            theme_mode: ThemeMode::Light,
        }
    }

    /// Switches between Light and Dark themes immediately without restarting the app,
    /// and optionally persists the choice off-thread to SQLite `app_settings`.
    pub fn set_theme_mode(&mut self, mode: ThemeMode, persist: bool, cx: &mut Context<Self>) {
        self.theme_mode = mode;
        crate::ui::theme::apply_rbeaver_theme(mode, cx);
        if persist {
            let value = match mode {
                ThemeMode::Light => "light",
                ThemeMode::Dark => "dark",
            };
            let _ = TokioBridge::spawn_blocking(move || {
                let store = LocalStore::open_default()?;
                store.set_setting("theme_mode", value)
            });
        }
        cx.notify();
    }

    /// Toggles the UI theme between Light Mode and Dark Mode and persists the choice.
    pub fn toggle_theme_mode(&mut self, cx: &mut Context<Self>) {
        let next = match self.theme_mode {
            ThemeMode::Light => ThemeMode::Dark,
            ThemeMode::Dark => ThemeMode::Light,
        };
        self.set_theme_mode(next, true, cx);
    }

    /// Starts the single async pump bridging background pipeline events into `AppState`.
    pub fn start_pipeline_pump(&mut self, cx: &mut Context<Self>) {
        let Some(mut rx) = self.pipeline_rx.take() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            // `tokio::sync::mpsc::UnboundedReceiver::recv` is purely waker-driven and
            // runs cleanly on GPUI's async executor without extra dependencies.
            while let Some(ev) = rx.recv().await {
                if this
                    .update(cx, |state, cx| state.apply_pipeline_event(ev, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn apply_pipeline_event(&mut self, event: PipelineEvent, cx: &mut Context<Self>) {
        match event {
            PipelineEvent::PhaseChanged { op_id, label } => {
                if self.operations.set_label(op_id, label) {
                    cx.notify();
                }
            }
            PipelineEvent::SessionConnected {
                connection_id,
                session,
                server_version,
                latency_ms,
                active_database,
                databases,
            } => {
                self.connecting.remove(&connection_id);
                self.last_latency_ms = Some(latency_ms);
                if let Ok(mut cache) = self.catalog_cache.write() {
                    cache
                        .get_or_create(connection_id)
                        .set_databases(databases.clone());
                }
                let conn_name = self
                    .find_connection(connection_id)
                    .map(|c| c.name.clone())
                    .unwrap_or_default();
                let existing_txn = self
                    .sessions
                    .get(&connection_id)
                    .map(|s| s.txn.clone());
                let txn = match existing_txn {
                    // Fresh reconnect resets any previous in-flight manual txn state.
                    Some(_) | None => TransactionState::new_auto(),
                };
                self.sessions.insert(
                    connection_id,
                    ActiveSession {
                        session,
                        server_version: server_version.clone(),
                        latency_ms,
                        active_database,
                        txn,
                        databases: databases.clone(),
                    },
                );
                self.status_message =
                    format!("Connected to '{conn_name}' ({latency_ms} ms) • {server_version}")
                        .into();
                cx.emit(AppStateEvent::SessionConnected {
                    connection_id,
                    databases,
                });
                cx.emit(AppStateEvent::ActiveSelectionChanged);
                cx.notify();
            }
            PipelineEvent::SessionError {
                connection_id,
                message,
            } => {
                self.connecting.remove(&connection_id);
                let conn_name = self
                    .find_connection(connection_id)
                    .map(|c| c.name.clone())
                    .unwrap_or_default();
                self.status_message = format!("Connect failed ({conn_name}): {message}").into();
                cx.emit(AppStateEvent::SessionError {
                    connection_id,
                    message,
                });
                cx.emit(AppStateEvent::StatusUpdated);
                cx.notify();
            }
            PipelineEvent::Finished { op_id, elapsed } => {
                if self.operations.finish(op_id, elapsed) {
                    cx.notify();
                }
            }
        }
    }

    pub fn register_operation(
        &mut self,
        connection_id: Uuid,
        label: impl Into<SharedString>,
        cancel: CancellationToken,
        cx: &mut Context<Self>,
    ) -> u64 {
        let op_id = self.operations.register(connection_id, label, cancel);
        self.ensure_adaptive_timer(cx);
        cx.notify();
        op_id
    }

    pub fn cancel_current_operation(&mut self, cx: &mut Context<Self>) {
        if self.operations.mark_cancelling(None) {
            self.status_message = "Cancelling operation...".into();
            cx.emit(AppStateEvent::StatusUpdated);
            cx.notify();
        }
    }

    fn ensure_adaptive_timer(&mut self, cx: &mut Context<Self>) {
        if self.timer_running {
            return;
        }
        self.timer_running = true;
        cx.spawn(async move |this, cx| {
            loop {
                let next_sleep = this
                    .update(cx, |state, _| {
                        state
                            .operations
                            .current()
                            .map(|op| adaptive_timer_interval(op.started_at.elapsed()))
                    })
                    .ok()
                    .flatten();

                let Some(interval) = next_sleep else {
                    let _ = this.update(cx, |state, _| {
                        state.timer_running = false;
                    });
                    break;
                };

                cx.background_executor().timer(interval).await;

                let keep_going = this
                    .update(cx, |state, cx| {
                        if state.operations.is_empty() {
                            state.timer_running = false;
                            false
                        } else {
                            cx.notify();
                            true
                        }
                    })
                    .unwrap_or(false);

                if !keep_going {
                    break;
                }
            }
        })
        .detach();
    }

    pub fn set_completion_case_mode(&mut self, mode: KeywordCaseMode, cx: &mut Context<Self>) {
        if self.completion_case_mode != mode {
            self.completion_case_mode = mode;
            cx.emit(AppStateEvent::ActiveSelectionChanged);
            cx.notify();
        }
    }

    pub fn invalidate_database_cache(&self, connection_id: Uuid, database: &str) {
        if let Ok(mut cache) = self.catalog_cache.write() {
            cache.invalidate_database(connection_id, database);
        }
    }

    pub fn active_connection(&self) -> Option<&ConnectionConfig> {
        let id = self.active_connection_id?;
        self.connections.iter().find(|c| c.id == id)
    }

    pub fn active_session(&self) -> Option<&ActiveSession> {
        let id = self.active_connection_id?;
        self.sessions.get(&id)
    }

    pub fn find_connection(&self, id: Uuid) -> Option<&ConnectionConfig> {
        self.connections.iter().find(|c| c.id == id)
    }

    pub fn is_connected(&self, id: Uuid) -> bool {
        self.sessions.contains_key(&id)
    }

    pub fn is_connecting(&self, id: Uuid) -> bool {
        self.connecting.contains(&id)
    }

    pub fn set_status(&mut self, msg: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.status_message = msg.into();
        cx.emit(AppStateEvent::StatusUpdated);
        cx.notify();
    }

    pub fn set_active_connection(&mut self, id: Option<Uuid>, cx: &mut Context<Self>) {
        if self.active_connection_id != id {
            self.active_connection_id = id;
            cx.emit(AppStateEvent::ActiveSelectionChanged);
            cx.notify();
        }
    }

    pub fn request_open_connection_dialog(
        &mut self,
        mode: ConnectionDialogMode,
        cx: &mut Context<Self>,
    ) {
        cx.emit(AppStateEvent::OpenConnectionDialog(mode));
    }

    pub fn request_delete_connection(&mut self, id: Uuid, cx: &mut Context<Self>) {
        cx.emit(AppStateEvent::RequestDeleteConnection(id));
    }

    pub fn request_open_sql_editor(
        &mut self,
        connection_id: Option<Uuid>,
        database: Option<String>,
        cx: &mut Context<Self>,
    ) {
        cx.emit(AppStateEvent::OpenSqlEditor {
            connection_id: connection_id.or(self.active_connection_id),
            database: database.or_else(|| {
                self.active_session()
                    .and_then(|s| s.active_database.clone())
            }),
        });
    }

    pub fn request_open_object_viewer(
        &mut self,
        connection_id: Uuid,
        database: String,
        schema: Option<String>,
        object_name: Option<String>,
        cx: &mut Context<Self>,
    ) {
        cx.emit(AppStateEvent::OpenObjectViewer {
            connection_id,
            database,
            schema,
            object_name,
        });
    }

    pub fn notify_schema_metadata_changed(
        &mut self,
        connection_id: Uuid,
        database: String,
        table: String,
        cx: &mut Context<Self>,
    ) {
        if let Ok(mut cache) = self.catalog_cache.write() {
            cache.invalidate_table(connection_id, &database, &table);
        }
        cx.emit(AppStateEvent::SchemaMetadataChanged {
            connection_id,
            database,
            table,
        });
    }

    /// Loads saved connection profiles from SQLite off the UI thread.
    pub fn load_connections(&mut self, cx: &mut Context<Self>) {
        self.set_status("Loading saved connections...", cx);
        let rx = TokioBridge::spawn_blocking(|| {
            let store = LocalStore::open_default()?;
            store.list_connections()
        });

        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update(cx, |state, cx| match result {
                Ok(conns) => {
                    let count = conns.len();
                    state.connections = conns;
                    if state.active_connection_id.is_none() {
                        state.active_connection_id = state.connections.first().map(|c| c.id);
                    }
                    state.status_message = if count == 0 {
                        "No saved connections — click '+ Connection' to add one".into()
                    } else {
                        format!("Loaded {count} saved connection(s)").into()
                    };
                    cx.emit(AppStateEvent::ConnectionsChanged);
                    cx.emit(AppStateEvent::ActiveSelectionChanged);
                    cx.notify();
                }
                Err(err) => {
                    tracing::error!("Failed to load connections: {err}");
                    state.status_message = format!("Storage error: {err}").into();
                    cx.emit(AppStateEvent::StatusUpdated);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Persists a connection profile in SQLite and its secrets in the OS Keyring off-thread.
    pub fn save_connection(
        &mut self,
        mut config: ConnectionConfig,
        secrets: ConnectionSecrets,
        update_secrets: bool,
        cx: &mut Context<Self>,
    ) {
        config.updated_at = Utc::now();
        let saved_config = config.clone();
        self.set_status(format!("Saving '{}'...", config.name), cx);

        let rx = TokioBridge::spawn_blocking(move || -> Result<(), String> {
            let store = LocalStore::open_default().map_err(|e| e.to_string())?;
            store
                .save_connection(&saved_config)
                .map_err(|e| e.to_string())?;
            if update_secrets {
                let keyring = KeyringSecretStore::default();
                keyring
                    .set_secrets(saved_config.id, &secrets)
                    .map_err(|e| e.to_string())?;
            }
            Ok(())
        });

        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update(cx, |state, cx| match result {
                Ok(()) => {
                    let conn_id = config.id;
                    let conn_name = config.name.clone();
                    if let Some(existing) = state.connections.iter_mut().find(|c| c.id == conn_id) {
                        *existing = config;
                    } else {
                        state.connections.push(config);
                        state
                            .connections
                            .sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
                    }
                    state.active_connection_id = Some(conn_id);
                    state.status_message = format!("Saved connection '{conn_name}'").into();
                    cx.emit(AppStateEvent::ConnectionsChanged);
                    cx.emit(AppStateEvent::ActiveSelectionChanged);
                    cx.notify();
                }
                Err(err) => {
                    tracing::error!("Failed to save connection: {err}");
                    state.status_message = format!("Failed to save connection: {err}").into();
                    cx.emit(AppStateEvent::StatusUpdated);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Deletes a connection from SQLite and OS Keyring (closing any active session first).
    pub fn delete_connection(&mut self, id: Uuid, cx: &mut Context<Self>) {
        self.operations.cancel_for_connection(id);
        self.pipeline_coordinator.schedule_remove(id);
        if let Ok(mut cache) = self.catalog_cache.write() {
            cache.invalidate_connection(id);
        }
        if let Some(active) = self.sessions.remove(&id) {
            let session = active.session;
            let coordinator = self.pipeline_coordinator.clone();
            let _ = TokioBridge::spawn(async move {
                let _ = coordinator.remove_session(id).await;
                let _ = session.close().await;
            });
            cx.emit(AppStateEvent::SessionDisconnected(id));
        }

        let name = self
            .find_connection(id)
            .map(|c| c.name.clone())
            .unwrap_or_else(|| id.to_string());
        self.set_status(format!("Deleting '{name}'..."), cx);

        let rx = TokioBridge::spawn_blocking(move || -> Result<(), String> {
            let store = LocalStore::open_default().map_err(|e| e.to_string())?;
            store.delete_connection(id).map_err(|e| e.to_string())?;
            let keyring = KeyringSecretStore::default();
            let _ = keyring.delete_secrets(id);
            Ok(())
        });

        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update(cx, |state, cx| match result {
                Ok(()) => {
                    state.connections.retain(|c| c.id != id);
                    if state.active_connection_id == Some(id) {
                        state.active_connection_id = state.connections.first().map(|c| c.id);
                    }
                    state.status_message = format!("Deleted connection '{name}'").into();
                    cx.emit(AppStateEvent::ConnectionsChanged);
                    cx.emit(AppStateEvent::ActiveSelectionChanged);
                    cx.notify();
                }
                Err(err) => {
                    state.status_message = format!("Delete failed: {err}").into();
                    cx.emit(AppStateEvent::StatusUpdated);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Connects to a saved profile asynchronously through the unified pipeline coordinator
    /// so it supports bottom-bar timer, Cancel button, and coalesced reconnects.
    pub fn connect(&mut self, id: Uuid, cx: &mut Context<Self>) {
        if self
            .sessions
            .get(&id)
            .is_some_and(|s| !s.session.is_closed())
            || self.connecting.contains(&id)
        {
            self.set_active_connection(Some(id), cx);
            return;
        }
        let Some(config) = self.find_connection(id).cloned() else {
            return;
        };

        self.connecting.insert(id);
        self.active_connection_id = Some(id);
        self.status_message = format!("Connecting to '{}'...", config.name).into();
        let cancel = CancellationToken::new();
        let op_id = self.register_operation(id, "Connecting...", cancel.clone(), cx);
        let coordinator = self.pipeline_coordinator.clone();
        cx.emit(AppStateEvent::ActiveSelectionChanged);
        cx.emit(AppStateEvent::StatusUpdated);
        cx.notify();

        let rx = TokioBridge::spawn(async move {
            let started = Instant::now();
            let res = coordinator
                .ensure_session(&config, None, None, Some(op_id), &cancel)
                .await;
            let elapsed = started.elapsed();
            coordinator.emit(PipelineEvent::Finished { op_id, elapsed });
            res
        });

        cx.spawn(async move |this, cx| {
            let result = rx.await.unwrap_or_else(|_| {
                Err(CoreError::ConnectionFailed(
                    "Connection task was aborted unexpectedly".to_string(),
                ))
            });
            let _ = this.update(cx, |state, cx| {
                state.connecting.remove(&id);
                if matches!(result, Err(CoreError::Cancelled)) {
                    let conn_name = state
                        .find_connection(id)
                        .map(|c| c.name.clone())
                        .unwrap_or_default();
                    state.status_message = format!("Cancelled connecting to '{conn_name}'").into();
                    cx.emit(AppStateEvent::StatusUpdated);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Closes an active session cleanly in the background.
    pub fn disconnect(&mut self, id: Uuid, cx: &mut Context<Self>) {
        self.operations.cancel_for_connection(id);
        self.pipeline_coordinator.schedule_remove(id);
        if let Ok(mut cache) = self.catalog_cache.write() {
            cache.invalidate_connection(id);
        }
        if let Some(active) = self.sessions.remove(&id) {
            let conn_name = self
                .find_connection(id)
                .map(|c| c.name.clone())
                .unwrap_or_default();
            let session = active.session;
            let coordinator = self.pipeline_coordinator.clone();
            let _ = TokioBridge::spawn(async move {
                let _ = coordinator.remove_session(id).await;
                let _ = session.close().await;
            });
            self.status_message = format!("Disconnected from '{conn_name}'").into();
            cx.emit(AppStateEvent::SessionDisconnected(id));
            cx.emit(AppStateEvent::ActiveSelectionChanged);
            cx.notify();
        }
    }

    /// Switches the active database/schema for a connected (or auto-reconnected) session.
    pub fn set_active_database(&mut self, id: Uuid, database: String, cx: &mut Context<Self>) {
        let db_clone = database.clone();
        let coordinator = self.pipeline_coordinator.clone();
        self.set_status(format!("Switching active database to '{database}'..."), cx);

        let (_cancel, rx) = run_db_op_in_state(
            self,
            id,
            "Switching database...",
            None,
            RetryPolicy::ReconnectAndRetryOnce,
            None,
            move |session, _cancel| {
                let db = db_clone.clone();
                let coord = coordinator.clone();
                async move {
                    session.set_active_database(&db).await?;
                    coord.update_active_database(id, db).await;
                    Ok(())
                }
            },
            cx,
        );

        cx.spawn(async move |this, cx| {
            let Ok((result, elapsed)) = rx.await else {
                return;
            };
            let ms = elapsed.as_millis() as u64;
            let _ = this.update(cx, |state, cx| match result {
                Ok(()) => {
                    if let Some(active) = state.sessions.get_mut(&id) {
                        active.active_database = Some(database.clone());
                        active.latency_ms = ms;
                    }
                    state.last_latency_ms = Some(ms);
                    state.status_message =
                        format!("Active database set to '{database}' ({ms} ms)").into();
                    cx.emit(AppStateEvent::ActiveSelectionChanged);
                    cx.notify();
                }
                Err(CoreError::Cancelled) => {
                    state.status_message = "Database switch cancelled".into();
                    cx.emit(AppStateEvent::StatusUpdated);
                    cx.notify();
                }
                Err(err) => {
                    state.status_message = format!("Failed to switch database: {err}").into();
                    cx.emit(AppStateEvent::StatusUpdated);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Returns `true` if the session has an open manual transaction or uncommitted DML.
    pub fn has_uncommitted_transaction(&self, id: Uuid) -> bool {
        self.sessions
            .get(&id)
            .is_some_and(|s| s.txn.has_uncommitted())
    }

    /// Updates transaction state after a SQL statement succeeds on `id`.
    pub fn record_executed_statement(
        &mut self,
        id: Uuid,
        sql: &str,
        affected_rows: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        if let Some(active) = self.sessions.get_mut(&id) {
            let before = active.txn.clone();
            active.txn.record_statement(sql, affected_rows);
            if active.txn != before {
                cx.emit(AppStateEvent::ActiveSelectionChanged);
                cx.notify();
            }
        }
    }

    /// Updates transaction state after Data Grid SQL Preview persists statements inside a manual tx.
    pub fn record_grid_persist(
        &mut self,
        id: Uuid,
        statement_count: usize,
        affected_rows: u64,
        cx: &mut Context<Self>,
    ) {
        if let Some(active) = self.sessions.get_mut(&id) {
            let before = active.txn.clone();
            active.txn.record_grid_persist(statement_count, affected_rows);
            if active.txn != before {
                cx.emit(AppStateEvent::ActiveSelectionChanged);
                cx.notify();
            }
        }
    }

    /// Requests disconnecting a session, prompting if there is an uncommitted transaction.
    pub fn request_disconnect(&mut self, id: Uuid, cx: &mut Context<Self>) {
        if self.has_uncommitted_transaction(id) {
            cx.emit(AppStateEvent::ConfirmUncommittedTransaction {
                connection_id: id,
                action: PendingTxnAction::Disconnect,
            });
        } else {
            self.disconnect(id, cx);
        }
    }

    /// Requests toggling auto-commit, prompting if switching to Auto with uncommitted changes.
    pub fn request_set_auto_commit(&mut self, id: Uuid, enabled: bool, cx: &mut Context<Self>) {
        if enabled && self.has_uncommitted_transaction(id) {
            cx.emit(AppStateEvent::ConfirmUncommittedTransaction {
                connection_id: id,
                action: PendingTxnAction::SwitchToAutoCommit,
            });
        } else {
            self.set_auto_commit(id, enabled, cx);
        }
    }

    /// Emits a confirmation request when a SQL tab closes while its session has uncommitted work.
    pub fn request_confirm_tab_close(
        &mut self,
        connection_id: Uuid,
        panel: Entity<SqlEditorPanel>,
        cx: &mut Context<Self>,
    ) {
        cx.emit(AppStateEvent::PromptUncommittedOnTabClose {
            connection_id,
            panel,
        });
    }

    /// Toggles auto-commit mode on the active session.
    pub fn set_auto_commit(&mut self, id: Uuid, enabled: bool, cx: &mut Context<Self>) {
        let (_cancel, rx) = run_db_op_in_state(
            self,
            id,
            "Updating transaction mode...",
            None,
            RetryPolicy::NoRetryInManualTxn,
            None,
            move |session, _cancel| async move { session.set_auto_commit(enabled).await },
            cx,
        );

        cx.spawn(async move |this, cx| {
            let Ok((result, _)) = rx.await else {
                return;
            };
            let _ = this.update(cx, |state, cx| match result {
                Ok(()) => {
                    if let Some(active) = state.sessions.get_mut(&id) {
                        active.txn.on_mode_changed(if enabled {
                            TransactionMode::Auto
                        } else {
                            TransactionMode::Manual
                        });
                    }
                    state.status_message = if enabled {
                        "Transaction mode: Auto-Commit".into()
                    } else {
                        "Transaction mode: Manual (Commit / Rollback enabled)".into()
                    };
                    cx.emit(AppStateEvent::ActiveSelectionChanged);
                    cx.notify();
                }
                Err(err) => {
                    state.status_message = format!("Transaction mode error: {err}").into();
                    cx.emit(AppStateEvent::StatusUpdated);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Commits the current manual transaction.
    pub fn commit(&mut self, id: Uuid, cx: &mut Context<Self>) {
        self.commit_and_then(id, None, cx);
    }

    /// Commits the current manual transaction and optionally executes a follow-up action.
    pub fn commit_and_then(
        &mut self,
        id: Uuid,
        then: Option<PendingTxnAction>,
        cx: &mut Context<Self>,
    ) {
        let (_cancel, rx) = run_db_op_in_state(
            self,
            id,
            "Committing transaction...",
            None,
            RetryPolicy::NoRetryInManualTxn,
            None,
            move |session, _cancel| async move { session.commit().await },
            cx,
        );

        cx.spawn(async move |this, cx| {
            let Ok((result, _)) = rx.await else {
                return;
            };
            let _ = this.update(cx, |state, cx| match result {
                Ok(()) => {
                    if let Some(active) = state.sessions.get_mut(&id) {
                        active.txn.on_commit();
                    }
                    state.status_message = "Transaction committed".into();
                    cx.emit(AppStateEvent::ActiveSelectionChanged);
                    cx.emit(AppStateEvent::StatusUpdated);
                    match then {
                        Some(PendingTxnAction::Disconnect) => state.disconnect(id, cx),
                        Some(PendingTxnAction::SwitchToAutoCommit) => {
                            state.set_auto_commit(id, true, cx)
                        }
                        None => {}
                    }
                    cx.notify();
                }
                Err(err) => {
                    state.status_message = format!("Commit failed: {err}").into();
                    cx.emit(AppStateEvent::StatusUpdated);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Rolls back the current manual transaction.
    pub fn rollback(&mut self, id: Uuid, cx: &mut Context<Self>) {
        self.rollback_and_then(id, None, cx);
    }

    /// Rolls back the current manual transaction and optionally executes a follow-up action.
    pub fn rollback_and_then(
        &mut self,
        id: Uuid,
        then: Option<PendingTxnAction>,
        cx: &mut Context<Self>,
    ) {
        let (_cancel, rx) = run_db_op_in_state(
            self,
            id,
            "Rolling back transaction...",
            None,
            RetryPolicy::NoRetryInManualTxn,
            None,
            move |session, _cancel| async move { session.rollback().await },
            cx,
        );

        cx.spawn(async move |this, cx| {
            let Ok((result, _)) = rx.await else {
                return;
            };
            let _ = this.update(cx, |state, cx| match result {
                Ok(()) => {
                    if let Some(active) = state.sessions.get_mut(&id) {
                        active.txn.on_rollback();
                    }
                    state.status_message = "Transaction rolled back".into();
                    cx.emit(AppStateEvent::ActiveSelectionChanged);
                    cx.emit(AppStateEvent::StatusUpdated);
                    match then {
                        Some(PendingTxnAction::Disconnect) => state.disconnect(id, cx),
                        Some(PendingTxnAction::SwitchToAutoCommit) => {
                            state.set_auto_commit(id, true, cx)
                        }
                        None => {}
                    }
                    cx.notify();
                }
                Err(err) => {
                    state.status_message = format!("Rollback failed: {err}").into();
                    cx.emit(AppStateEvent::StatusUpdated);
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

/// Instantiates the appropriate built-in Pure-Rust driver for an [`EngineKind`].
pub fn driver_for_engine(engine: EngineKind) -> Box<dyn DatabaseDriver> {
    match engine {
        EngineKind::MySql => Box::new(MySqlDriver::mysql()),
        EngineKind::MariaDb => Box::new(MySqlDriver::mariadb()),
        EngineKind::PostgreSql => Box::new(PostgresDriver::new()),
    }
}

/// Creates a duplicate copy of a [`ConnectionConfig`] with a fresh UUID and `" (Copy)"` suffix.
pub fn duplicate_connection_config(src: &ConnectionConfig) -> ConnectionConfig {
    let now = Utc::now();
    let mut copy = src.clone();
    copy.id = Uuid::new_v4();
    copy.name = format!("{} (Copy)", src.name);
    copy.created_at = now;
    copy.updated_at = now;
    copy
}

/// Returns the accent color for a connection's [`EnvironmentTag`], tuned for contrast
/// against either Dark or Light surfaces.
pub fn env_tag_color(tag: EnvironmentTag, is_dark: bool) -> Hsla {
    if is_dark {
        match tag {
            EnvironmentTag::Production => hsla(0.0, 0.78, 0.56, 1.0), // Crimson Red
            EnvironmentTag::Staging => hsla(0.10, 0.85, 0.52, 1.0),   // Amber / Orange
            EnvironmentTag::Dev => hsla(0.58, 0.78, 0.58, 1.0),       // Blue
            EnvironmentTag::Local => hsla(0.41, 0.65, 0.46, 1.0),     // Emerald Green
        }
    } else {
        match tag {
            EnvironmentTag::Production => hsla(0.0, 0.72, 0.44, 1.0), // Crimson Red
            EnvironmentTag::Staging => hsla(0.08, 0.86, 0.36, 1.0),   // Deep Amber
            EnvironmentTag::Dev => hsla(0.61, 0.78, 0.44, 1.0),       // Cobalt Blue
            EnvironmentTag::Local => hsla(0.41, 0.72, 0.29, 1.0),     // Deep Emerald
        }
    }
}

/// Short uppercase badge label for an [`EnvironmentTag`].
pub const fn env_tag_badge(tag: EnvironmentTag) -> &'static str {
    match tag {
        EnvironmentTag::Production => "PROD",
        EnvironmentTag::Staging => "STAGING",
        EnvironmentTag::Dev => "DEV",
        EnvironmentTag::Local => "LOCAL",
    }
}

/// Short badge label for an [`EngineKind`].
pub const fn engine_short_badge(engine: EngineKind) -> &'static str {
    match engine {
        EngineKind::MySql => "MySQL",
        EngineKind::MariaDb => "Maria",
        EngineKind::PostgreSql => "PG",
    }
}

/// Formats the current system local timezone offset (e.g. `GMT+07:00`).
pub fn local_timezone_label() -> String {
    let offset_secs = Local::now().offset().local_minus_utc();
    let sign = if offset_secs >= 0 { '+' } else { '-' };
    let abs = offset_secs.unsigned_abs();
    let hours = abs / 3600;
    let mins = (abs % 3600) / 60;
    format!("GMT{sign}{hours:02}:{mins:02}")
}

#[cfg(test)]
mod tests {
    use super::{driver_for_engine, duplicate_connection_config, local_timezone_label};
    use rbeaver_core::{ConnectionConfig, EngineKind};

    #[test]
    fn driver_factory_matches_engine() {
        assert_eq!(driver_for_engine(EngineKind::MySql).engine(), EngineKind::MySql);
        assert_eq!(driver_for_engine(EngineKind::MariaDb).engine(), EngineKind::MariaDb);
        assert_eq!(
            driver_for_engine(EngineKind::PostgreSql).engine(),
            EngineKind::PostgreSql
        );
    }

    #[test]
    fn duplicate_config_gets_new_id_and_suffix() {
        let src = ConnectionConfig::new("Prod DB", EngineKind::PostgreSql, "db.example.com", "ro");
        let dup = duplicate_connection_config(&src);
        assert_ne!(src.id, dup.id);
        assert_eq!(dup.name, "Prod DB (Copy)");
        assert_eq!(dup.host, src.host);
        assert_eq!(dup.port, 5432);
    }

    #[test]
    fn timezone_label_is_well_formed() {
        let tz = local_timezone_label();
        assert!(tz.starts_with("GMT+") || tz.starts_with("GMT-"));
        assert_eq!(tz.len(), 9);
    }
}
