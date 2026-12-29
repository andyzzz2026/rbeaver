//! Unified Database Operation Pipeline, Coalesced Reconnect Coordinator,
//! Operation Tracker, and Adaptive Elapsed Time Formatting for RBeaver.
//!
//! Every database operation across the IDE (open table, SQL query, grid refresh,
//! DML insert/update/delete, DDL create/alter/drop, navigator expand, object viewer,
//! active database switch, and transaction controls) routes through this pipeline so:
//!
//! 1. Dead or closed sessions (including dropped SSH tunnels) are detected and
//!    transparently reconnected (coalesced to 1 reconnect per connection).
//! 2. The bottom status bar displays live operation status, adaptive elapsed time
//!    (`0.1s..0.9s` under 1s, `1s, 2s, ...` at/above 1s), and a working `Cancel` button.
//! 3. Server-side cancellation (`KILL QUERY` / `CancelRequest`) and in-flight connect
//!    cancellation share the exact same [`CancellationToken`].

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use gpui_kit::*;
use rbeaver_core::{
    ConnectionConfig, ConnectionSecrets, CoreError, CoreResult, DatabaseInfo, DatabaseSession,
};
use rbeaver_storage::{KeyringSecretStore, SecretStore};
use tokio::sync::{Mutex as AsyncMutex, RwLock as AsyncRwLock, mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::state::{AppState, driver_for_engine};
use crate::tokio_bridge::TokioBridge;

/// Formats an elapsed duration for the bottom status bar per user specification:
/// - `< 1000 ms`: `0.1s` step increments (`0.1s`, `0.2s`, ..., `0.9s`)
/// - `>= 1000 ms`: `1s` step increments (`1s`, `2s`, ..., `10s`, ..., `100s`)
pub fn format_process_elapsed(elapsed: Duration) -> String {
    let ms = elapsed.as_millis() as u64;
    if ms < 1000 {
        let tenths = (ms / 100).clamp(1, 9);
        format!("0.{tenths}s")
    } else {
        let secs = ms / 1000;
        format!("{secs}s")
    }
}

/// Adaptive timer tick interval matching [`format_process_elapsed`].
pub fn adaptive_timer_interval(elapsed: Duration) -> Duration {
    if elapsed < Duration::from_secs(1) {
        Duration::from_millis(100)
    } else {
        Duration::from_millis(1000)
    }
}

/// Retry behavior when a database operation encounters a connection-lost error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryPolicy {
    /// Automatically connect if closed, and on connection-lost error perform
    /// one full session reconnect (including SSH tunnel) and retry the operation once.
    ReconnectAndRetryOnce,
    /// Automatically connect if closed, but never retry when the session is inside
    /// an uncommitted manual transaction (since the server may have rolled it back).
    NoRetryInManualTxn,
}

/// A live foreground database operation displayed in the bottom status bar.
#[derive(Debug, Clone)]
pub struct ActiveOperation {
    pub id: u64,
    pub connection_id: Uuid,
    pub label: SharedString,
    pub started_at: Instant,
    pub cancel: CancellationToken,
    pub cancelling: bool,
}

/// Pure-Rust tracker for active database operations (unit-testable without GPUI).
#[derive(Debug, Default)]
pub struct OperationTracker {
    pub active: Vec<ActiveOperation>,
    pub last_elapsed: Option<Duration>,
    next_id: u64,
}

impl OperationTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(
        &mut self,
        connection_id: Uuid,
        label: impl Into<SharedString>,
        cancel: CancellationToken,
    ) -> u64 {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let id = self.next_id;
        self.active.push(ActiveOperation {
            id,
            connection_id,
            label: label.into(),
            started_at: Instant::now(),
            cancel,
            cancelling: false,
        });
        id
    }

    pub fn set_label(&mut self, op_id: u64, label: impl Into<SharedString>) -> bool {
        if let Some(op) = self.active.iter_mut().find(|o| o.id == op_id) {
            if !op.cancelling {
                op.label = label.into();
            }
            true
        } else {
            false
        }
    }

    /// Marks the specified operation (or the most recent foreground operation if `None`)
    /// as cancelling and triggers its [`CancellationToken`].
    pub fn mark_cancelling(&mut self, op_id: Option<u64>) -> bool {
        let target = match op_id {
            Some(id) => self.active.iter_mut().find(|o| o.id == id),
            None => self.active.last_mut(),
        };
        if let Some(op) = target {
            op.cancelling = true;
            op.label = "Cancelling...".into();
            op.cancel.cancel();
            true
        } else {
            false
        }
    }

    /// Marks all active operations for a given connection as cancelling (used on disconnect/delete).
    pub fn cancel_for_connection(&mut self, connection_id: Uuid) {
        for op in &mut self.active {
            if op.connection_id == connection_id {
                op.cancelling = true;
                op.label = "Cancelling...".into();
                op.cancel.cancel();
            }
        }
    }

    pub fn finish(&mut self, op_id: u64, elapsed: Duration) -> bool {
        let before = self.active.len();
        self.active.retain(|o| o.id != op_id);
        let removed = self.active.len() != before;
        if removed {
            self.last_elapsed = Some(elapsed);
        }
        removed
    }

    pub fn current(&self) -> Option<&ActiveOperation> {
        self.active.last()
    }

    pub fn extra_count(&self) -> usize {
        self.active.len().saturating_sub(1)
    }

    pub fn is_empty(&self) -> bool {
        self.active.is_empty()
    }
}

/// Snapshot of a connected session inside [`ReconnectCoordinator`].
#[derive(Clone)]
pub struct SessionEntry {
    pub generation: u64,
    pub session: Arc<dyn DatabaseSession>,
    pub active_database: Option<String>,
}

/// Background-to-UI state notifications emitted by the unified pipeline.
pub enum PipelineEvent {
    PhaseChanged {
        op_id: u64,
        label: SharedString,
    },
    SessionConnected {
        connection_id: Uuid,
        session: Arc<dyn DatabaseSession>,
        server_version: String,
        latency_ms: u64,
        active_database: Option<String>,
        databases: Vec<DatabaseInfo>,
    },
    SessionError {
        connection_id: Uuid,
        message: String,
    },
    Finished {
        op_id: u64,
        elapsed: Duration,
    },
}

/// Coordinates per-connection coalesced (re)connection and tracks live session generations
/// on the Tokio side so concurrent operations never open duplicate sessions/SSH tunnels.
pub struct ReconnectCoordinator {
    locks: StdMutex<HashMap<Uuid, Arc<AsyncMutex<()>>>>,
    registry: AsyncRwLock<HashMap<Uuid, SessionEntry>>,
    next_gen: AtomicU64,
    event_tx: mpsc::UnboundedSender<PipelineEvent>,
}

impl ReconnectCoordinator {
    pub fn new() -> (Self, mpsc::UnboundedReceiver<PipelineEvent>) {
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        (
            Self {
                locks: StdMutex::new(HashMap::new()),
                registry: AsyncRwLock::new(HashMap::new()),
                next_gen: AtomicU64::new(1),
                event_tx,
            },
            event_rx,
        )
    }

    pub fn emit(&self, event: PipelineEvent) {
        let _ = self.event_tx.send(event);
    }

    fn conn_lock(&self, conn_id: Uuid) -> Arc<AsyncMutex<()>> {
        let mut map = self.locks.lock().expect("reconnect locks poisoned");
        map.entry(conn_id)
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone()
    }

    pub async fn get_entry(&self, conn_id: Uuid) -> Option<SessionEntry> {
        self.registry.read().await.get(&conn_id).cloned()
    }

    pub async fn register_session(
        &self,
        conn_id: Uuid,
        session: Arc<dyn DatabaseSession>,
        active_database: Option<String>,
    ) -> u64 {
        let generation = self.next_gen.fetch_add(1, Ordering::AcqRel);
        let entry = SessionEntry {
            generation,
            session,
            active_database,
        };
        self.registry.write().await.insert(conn_id, entry);
        generation
    }

    pub async fn update_active_database(&self, conn_id: Uuid, db: String) {
        if let Some(entry) = self.registry.write().await.get_mut(&conn_id) {
            entry.active_database = Some(db);
        }
    }

    pub async fn remove_session(&self, conn_id: Uuid) -> Option<SessionEntry> {
        self.registry.write().await.remove(&conn_id)
    }

    /// Synchronously removes a session from the registry when `TokioBridge` is available
    /// (called from `AppState::disconnect` / `delete_connection`).
    pub fn schedule_remove(&self, conn_id: Uuid) {
        if let Ok(mut map) = self.registry.try_write() {
            map.remove(&conn_id);
        }
    }

    /// Ensures a live (non-closed) session exists for `conn_id`.
    ///
    /// If `min_gen_after` is `Some(failed_gen)`, forces a reconnect unless another
    /// concurrent caller already produced a session with `generation > failed_gen`.
    pub async fn ensure_session(
        &self,
        config: &ConnectionConfig,
        min_gen_after: Option<u64>,
        target_db: Option<&str>,
        op_id: Option<u64>,
        cancel: &CancellationToken,
    ) -> CoreResult<SessionEntry> {
        let conn_id = config.id;

        // Fast path: live session already exists in registry and wasn't just reported dead.
        if min_gen_after.is_none()
            && let Some(entry) = self.get_entry(conn_id).await
            && !entry.session.is_closed()
        {
            return Ok(entry);
        }

        // Acquire per-connection reconnect lock so concurrent ops coalesce into 1 connect.
        let lock = self.conn_lock(conn_id);
        let _guard = tokio::select! {
            _ = cancel.cancelled() => return Err(CoreError::Cancelled),
            g = lock.lock() => g,
        };

        // Re-check under the lock in case a sibling task just connected/reconnected.
        if let Some(entry) = self.get_entry(conn_id).await
            && !entry.session.is_closed()
        {
            match min_gen_after {
                None => return Ok(entry),
                Some(failed_gen) if entry.generation > failed_gen => return Ok(entry),
                Some(_) => {}
            }
        }

        if cancel.is_cancelled() {
            return Err(CoreError::Cancelled);
        }

        if let Some(id) = op_id {
            let label = if min_gen_after.is_some() {
                "Reconnecting..."
            } else {
                "Connecting..."
            };
            self.emit(PipelineEvent::PhaseChanged {
                op_id: id,
                label: label.into(),
            });
        }

        // Drop and close the stale/previous session if any.
        let prev_db = if let Some(old) = self.remove_session(conn_id).await {
            let db = old.active_database.clone();
            let old_session = old.session;
            tokio::spawn(async move {
                let _ = old_session.close().await;
            });
            db
        } else {
            None
        };

        let started = Instant::now();
        let secrets = load_secrets_cancellable(conn_id, cancel).await?;
        let driver = driver_for_engine(config.engine);

        let connect_res = tokio::select! {
            _ = cancel.cancelled() => return Err(CoreError::Cancelled),
            res = driver.connect(config, &secrets) => res,
        };

        let session = match connect_res {
            Ok(s) => s,
            Err(err) => {
                if !matches!(err, CoreError::Cancelled) {
                    self.emit(PipelineEvent::SessionError {
                        connection_id: conn_id,
                        message: err.to_string(),
                    });
                }
                return Err(err);
            }
        };

        let latency_ms = started.elapsed().as_millis() as u64;
        let server_version = session.server_version().to_owned();

        // Restore active database context if reconnecting or if caller requested one.
        let desired_db = target_db
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or(prev_db)
            .or_else(|| config.default_database.clone());

        if let Some(ref db_name) = desired_db {
            let _ = tokio::select! {
                _ = cancel.cancelled() => {
                    let _ = session.close().await;
                    return Err(CoreError::Cancelled);
                }
                res = session.set_active_database(db_name) => res,
            };
        }

        let active_db = session
            .active_database()
            .await
            .ok()
            .flatten()
            .or(desired_db);

        let databases = tokio::select! {
            _ = cancel.cancelled() => {
                let _ = session.close().await;
                return Err(CoreError::Cancelled);
            }
            res = session.list_databases() => res.unwrap_or_default(),
        };

        let session: Arc<dyn DatabaseSession> = Arc::from(session);
        let generation = self
            .register_session(conn_id, session.clone(), active_db.clone())
            .await;

        self.emit(PipelineEvent::SessionConnected {
            connection_id: conn_id,
            session: session.clone(),
            server_version,
            latency_ms,
            active_database: active_db.clone(),
            databases,
        });

        Ok(SessionEntry {
            generation,
            session,
            active_database: active_db,
        })
    }
}

async fn load_secrets_cancellable(
    conn_id: Uuid,
    cancel: &CancellationToken,
) -> CoreResult<ConnectionSecrets> {
    let task = tokio::task::spawn_blocking(move || {
        let keyring = KeyringSecretStore::default();
        keyring.get_secrets(conn_id).unwrap_or_default()
    });
    tokio::select! {
        _ = cancel.cancelled() => Err(CoreError::Cancelled),
        res = task => Ok(res.unwrap_or_default()),
    }
}

/// Dispatches any database operation through the unified pipeline:
/// 1. Registers an [`ActiveOperation`] in `AppState` (showing status + adaptive timer + Cancel).
/// 2. Checks the live session in `ReconnectCoordinator`; connects if missing or closed.
/// 3. Runs `op(session, cancel)`.
/// 4. On `is_connection_lost()` (when allowed by `retry_policy` and not cancelled),
///    transparently reconnects once (coalesced per connection) and retries `op`.
/// 5. Emits `PipelineEvent::Finished` so the status bar always cleans up cleanly.
pub fn run_db_op<T, F, Fut>(
    app_state: &Entity<AppState>,
    conn_id: Uuid,
    label: impl Into<SharedString>,
    target_db: Option<String>,
    retry_policy: RetryPolicy,
    external_cancel: Option<CancellationToken>,
    op: F,
    cx: &mut App,
) -> (CancellationToken, oneshot::Receiver<(CoreResult<T>, Duration)>)
where
    T: Send + 'static,
    F: Fn(Arc<dyn DatabaseSession>, CancellationToken) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = CoreResult<T>> + Send + 'static,
{
    app_state.update(cx, |state, cx| {
        run_db_op_in_state(
            state,
            conn_id,
            label,
            target_db,
            retry_policy,
            external_cancel,
            op,
            cx,
        )
    })
}

/// Same as [`run_db_op`], but for callers that already hold `&mut AppState`
/// (avoiding GPUI's `double_lease_panic` when calling from inside an `AppState` update).
pub fn run_db_op_in_state<T, F, Fut>(
    state: &mut AppState,
    conn_id: Uuid,
    label: impl Into<SharedString>,
    target_db: Option<String>,
    retry_policy: RetryPolicy,
    external_cancel: Option<CancellationToken>,
    op: F,
    cx: &mut Context<AppState>,
) -> (CancellationToken, oneshot::Receiver<(CoreResult<T>, Duration)>)
where
    T: Send + 'static,
    F: Fn(Arc<dyn DatabaseSession>, CancellationToken) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = CoreResult<T>> + Send + 'static,
{
    let op_label: SharedString = label.into();
    let cancel = external_cancel.unwrap_or_default();

    let op_id = state.register_operation(conn_id, op_label.clone(), cancel.clone(), cx);
    let coordinator = state.pipeline_coordinator.clone();
    let config_opt = state.find_connection(conn_id).cloned();
    let (has_uncommitted_txn, initial_session_snapshot) = match state.sessions.get(&conn_id) {
        Some(active) => (
            active.txn.has_uncommitted(),
            Some((active.session.clone(), active.active_database.clone())),
        ),
        None => (false, None),
    };

    let cancel_bg = cancel.clone();
    let rx = TokioBridge::spawn(async move {
        let started = Instant::now();

        let Some(config) = config_opt else {
            let elapsed = started.elapsed();
            coordinator.emit(PipelineEvent::Finished { op_id, elapsed });
            return (
                Err(CoreError::ConnectionFailed(
                    "Connection profile not found.".to_string(),
                )),
                elapsed,
            );
        };

        // Ensure registry knows about an existing session opened prior to pipeline lookup.
        if coordinator.get_entry(conn_id).await.is_none()
            && let Some((sess, db)) = initial_session_snapshot
            && !sess.is_closed()
        {
            coordinator.register_session(conn_id, sess, db).await;
        }

        let effective_target_db = target_db.as_deref();
        let can_retry_l2 = match retry_policy {
            RetryPolicy::ReconnectAndRetryOnce => true,
            RetryPolicy::NoRetryInManualTxn => !has_uncommitted_txn,
        };

        let result: CoreResult<T> = 'pipeline: {
            // Step 1: Ensure a live session (connects automatically if missing or closed).
            let mut entry = match coordinator
                .ensure_session(&config, None, effective_target_db, Some(op_id), &cancel_bg)
                .await
            {
                Ok(e) => e,
                Err(err) => break 'pipeline Err(err),
            };

            // Step 2: Run the operation (with at most 1 L2 full reconnect + retry).
            let max_attempts = if can_retry_l2 { 2 } else { 1 };
            let mut last_err = None;

            for attempt in 0..max_attempts {
                if cancel_bg.is_cancelled() {
                    break 'pipeline Err(CoreError::Cancelled);
                }
                coordinator.emit(PipelineEvent::PhaseChanged {
                    op_id,
                    label: op_label.clone(),
                });

                match op(entry.session.clone(), cancel_bg.clone()).await {
                    Ok(val) => break 'pipeline Ok(val),
                    Err(err) => {
                        let cancelled =
                            cancel_bg.is_cancelled() || matches!(err, CoreError::Cancelled);
                        if cancelled {
                            break 'pipeline Err(CoreError::Cancelled);
                        }
                        if attempt + 1 < max_attempts && err.is_connection_lost() {
                            tracing::info!(
                                "Connection lost during '{op_label}' ({err}); reconnecting and retrying once"
                            );
                            match coordinator
                                .ensure_session(
                                    &config,
                                    Some(entry.generation),
                                    effective_target_db,
                                    Some(op_id),
                                    &cancel_bg,
                                )
                                .await
                            {
                                Ok(fresh) => {
                                    entry = fresh;
                                    continue;
                                }
                                Err(reconn_err) => break 'pipeline Err(reconn_err),
                            }
                        }
                        last_err = Some(err);
                        break;
                    }
                }
            }

            Err(last_err.unwrap_or_else(|| {
                CoreError::ConnectionClosed("Database operation failed after reconnect".to_string())
            }))
        };

        let elapsed = started.elapsed();
        coordinator.emit(PipelineEvent::Finished { op_id, elapsed });
        (result, elapsed)
    });

    (cancel, rx)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio_util::sync::CancellationToken;
    use uuid::Uuid;

    use super::{OperationTracker, adaptive_timer_interval, format_process_elapsed};

    #[test]
    fn formats_process_elapsed_per_spec() {
        // Under 1s: 0.1s steps clamped to 0.1s..=0.9s
        assert_eq!(format_process_elapsed(Duration::from_millis(0)), "0.1s");
        assert_eq!(format_process_elapsed(Duration::from_millis(50)), "0.1s");
        assert_eq!(format_process_elapsed(Duration::from_millis(100)), "0.1s");
        assert_eq!(format_process_elapsed(Duration::from_millis(199)), "0.1s");
        assert_eq!(format_process_elapsed(Duration::from_millis(200)), "0.2s");
        assert_eq!(format_process_elapsed(Duration::from_millis(540)), "0.5s");
        assert_eq!(format_process_elapsed(Duration::from_millis(900)), "0.9s");
        assert_eq!(format_process_elapsed(Duration::from_millis(999)), "0.9s");

        // At/above 1s: 1s integer steps
        assert_eq!(format_process_elapsed(Duration::from_millis(1000)), "1s");
        assert_eq!(format_process_elapsed(Duration::from_millis(1999)), "1s");
        assert_eq!(format_process_elapsed(Duration::from_millis(2000)), "2s");
        assert_eq!(format_process_elapsed(Duration::from_millis(3490)), "3s");
        assert_eq!(format_process_elapsed(Duration::from_millis(10500)), "10s");
        assert_eq!(format_process_elapsed(Duration::from_millis(100_200)), "100s");
    }

    #[test]
    fn adaptive_timer_switches_at_one_second() {
        assert_eq!(
            adaptive_timer_interval(Duration::from_millis(0)),
            Duration::from_millis(100)
        );
        assert_eq!(
            adaptive_timer_interval(Duration::from_millis(999)),
            Duration::from_millis(100)
        );
        assert_eq!(
            adaptive_timer_interval(Duration::from_millis(1000)),
            Duration::from_millis(1000)
        );
        assert_eq!(
            adaptive_timer_interval(Duration::from_secs(12)),
            Duration::from_millis(1000)
        );
    }

    #[test]
    fn operation_tracker_lifecycle_register_update_cancel_finish() {
        let mut tracker = OperationTracker::new();
        assert!(tracker.is_empty());
        assert!(tracker.current().is_none());

        let conn_id = Uuid::new_v4();
        let tok1 = CancellationToken::new();
        let tok2 = CancellationToken::new();

        let id1 = tracker.register(conn_id, "Connecting...", tok1.clone());
        let id2 = tracker.register(conn_id, "Loading table data...", tok2.clone());
        assert_eq!(tracker.extra_count(), 1);
        assert_eq!(tracker.current().unwrap().id, id2);
        assert_eq!(tracker.current().unwrap().label.as_ref(), "Loading table data...");

        assert!(tracker.set_label(id2, "Querying data..."));
        assert_eq!(tracker.current().unwrap().label.as_ref(), "Querying data...");

        // Cancelling marks label and triggers token; subsequent phase updates do not overwrite.
        assert!(tracker.mark_cancelling(None));
        assert!(tok2.is_cancelled());
        assert!(!tok1.is_cancelled());
        assert_eq!(tracker.current().unwrap().label.as_ref(), "Cancelling...");
        tracker.set_label(id2, "Should not overwrite");
        assert_eq!(tracker.current().unwrap().label.as_ref(), "Cancelling...");

        assert!(tracker.finish(id2, Duration::from_millis(450)));
        assert_eq!(tracker.last_elapsed, Some(Duration::from_millis(450)));
        assert_eq!(tracker.extra_count(), 0);
        assert_eq!(tracker.current().unwrap().id, id1);

        assert!(tracker.finish(id1, Duration::from_millis(1200)));
        assert!(tracker.is_empty());
        assert_eq!(tracker.last_elapsed, Some(Duration::from_millis(1200)));
    }
}
