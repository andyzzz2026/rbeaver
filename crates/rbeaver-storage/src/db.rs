use chrono::{DateTime, Utc};
use directories::ProjectDirs;
use rbeaver_core::ConnectionConfig;
use rusqlite::{Connection, OptionalExtension, params};
use std::path::{Path, PathBuf};
use uuid::Uuid;

use crate::error::{StorageError, StorageResult};
use crate::models::{QueryHistoryEntry, SavedScript};
use crate::{APP_NAME, APP_ORGANIZATION, APP_QUALIFIER};

const CURRENT_SCHEMA_VERSION: i64 = 2;

/// Returns the default OS-appropriate SQLite database path for RBeaver.
pub fn default_db_path() -> StorageResult<PathBuf> {
    let dirs = ProjectDirs::from(APP_QUALIFIER, APP_ORGANIZATION, APP_NAME)
        .ok_or(StorageError::AppDataDirUnavailable)?;
    Ok(dirs.data_local_dir().join("rbeaver.db"))
}

/// Local SQLite store for connection profiles (without secrets), query history, and saved scripts.
pub struct LocalStore {
    conn: Connection,
}

impl LocalStore {
    /// Opens or creates the default RBeaver SQLite database in the OS local app-data directory.
    pub fn open_default() -> StorageResult<Self> {
        let path = default_db_path()?;
        Self::open_path(path)
    }

    /// Opens or creates a SQLite database at the specified filesystem path.
    pub fn open_path(path: impl AsRef<Path>) -> StorageResult<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        Self::init(conn)
    }

    /// Opens an ephemeral in-memory SQLite database (ideal for unit tests).
    pub fn open_in_memory() -> StorageResult<Self> {
        let conn = Connection::open_in_memory()?;
        Self::init(conn)
    }

    fn init(conn: Connection) -> StorageResult<Self> {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             PRAGMA synchronous = NORMAL;",
        )?;
        let store = Self { conn };
        store.run_migrations()?;
        Ok(store)
    }

    fn run_migrations(&self) -> StorageResult<()> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS schema_migrations (
                version INTEGER PRIMARY KEY,
                applied_at TEXT NOT NULL
            );",
        )?;

        let current_version: i64 = self
            .conn
            .query_row(
                "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
                [],
                |row| row.get(0),
            )?;

        if current_version < 1 {
            self.conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS connections (
                    id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    engine TEXT NOT NULL,
                    config_json TEXT NOT NULL,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );

                CREATE INDEX IF NOT EXISTS idx_connections_name
                    ON connections (name COLLATE NOCASE);

                CREATE TABLE IF NOT EXISTS query_history (
                    id TEXT PRIMARY KEY,
                    connection_id TEXT,
                    database_name TEXT,
                    sql TEXT NOT NULL,
                    executed_at TEXT NOT NULL,
                    execution_time_ms INTEGER NOT NULL,
                    row_count INTEGER,
                    success INTEGER NOT NULL,
                    error_message TEXT
                );

                CREATE INDEX IF NOT EXISTS idx_query_history_executed_at
                    ON query_history (executed_at DESC);

                CREATE INDEX IF NOT EXISTS idx_query_history_connection_id
                    ON query_history (connection_id, executed_at DESC);

                CREATE TABLE IF NOT EXISTS saved_scripts (
                    id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    connection_id TEXT,
                    database_name TEXT,
                    sql TEXT NOT NULL,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );

                CREATE INDEX IF NOT EXISTS idx_saved_scripts_updated_at
                    ON saved_scripts (updated_at DESC);",
            )?;

            self.conn.execute(
                "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
                params![1i64, Utc::now().to_rfc3339()],
            )?;
        }

        if current_version < 2 {
            self.conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS app_settings (
                    key TEXT PRIMARY KEY,
                    value TEXT NOT NULL
                );",
            )?;

            self.conn.execute(
                "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
                params![CURRENT_SCHEMA_VERSION, Utc::now().to_rfc3339()],
            )?;
        }

        Ok(())
    }

    // -------------------------------------------------------------------------
    // Connections CRUD
    // -------------------------------------------------------------------------

    /// Inserts or updates a connection profile (stored as JSON without secrets).
    pub fn save_connection(&self, config: &ConnectionConfig) -> StorageResult<()> {
        let config_json = serde_json::to_string(config)?;
        self.conn.execute(
            "INSERT INTO connections (id, name, engine, config_json, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(id) DO UPDATE SET
                name = excluded.name,
                engine = excluded.engine,
                config_json = excluded.config_json,
                updated_at = excluded.updated_at",
            params![
                config.id.to_string(),
                config.name,
                config.engine.as_str(),
                config_json,
                config.created_at.to_rfc3339(),
                config.updated_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn get_connection(&self, id: Uuid) -> StorageResult<Option<ConnectionConfig>> {
        let json: Option<String> = self
            .conn
            .query_row(
                "SELECT config_json FROM connections WHERE id = ?1",
                params![id.to_string()],
                |row| row.get(0),
            )
            .optional()?;

        match json {
            Some(raw) => Ok(Some(serde_json::from_str(&raw)?)),
            None => Ok(None),
        }
    }

    pub fn list_connections(&self) -> StorageResult<Vec<ConnectionConfig>> {
        let mut stmt = self
            .conn
            .prepare("SELECT config_json FROM connections ORDER BY name COLLATE NOCASE ASC")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;

        let mut results = Vec::new();
        for row in rows {
            let raw = row?;
            results.push(serde_json::from_str(&raw)?);
        }
        Ok(results)
    }

    pub fn delete_connection(&self, id: Uuid) -> StorageResult<bool> {
        let affected = self.conn.execute(
            "DELETE FROM connections WHERE id = ?1",
            params![id.to_string()],
        )?;
        Ok(affected > 0)
    }

    // -------------------------------------------------------------------------
    // Query History CRUD
    // -------------------------------------------------------------------------

    pub fn add_query_history(&self, entry: &QueryHistoryEntry) -> StorageResult<()> {
        self.conn.execute(
            "INSERT INTO query_history (
                id, connection_id, database_name, sql, executed_at,
                execution_time_ms, row_count, success, error_message
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                entry.id.to_string(),
                entry.connection_id.map(|id| id.to_string()),
                entry.database_name,
                entry.sql,
                entry.executed_at.to_rfc3339(),
                entry.execution_time_ms as i64,
                entry.row_count.map(|c| c as i64),
                if entry.success { 1i64 } else { 0i64 },
                entry.error_message,
            ],
        )?;
        Ok(())
    }

    pub fn list_query_history(
        &self,
        connection_id: Option<Uuid>,
        limit: usize,
    ) -> StorageResult<Vec<QueryHistoryEntry>> {
        let limit_i64 = limit as i64;
        let mut results = Vec::new();

        if let Some(conn_id) = connection_id {
            let mut stmt = self.conn.prepare(
                "SELECT id, connection_id, database_name, sql, executed_at,
                        execution_time_ms, row_count, success, error_message
                 FROM query_history
                 WHERE connection_id = ?1
                 ORDER BY executed_at DESC
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![conn_id.to_string(), limit_i64], map_history_row)?;
            for row in rows {
                results.push(row??);
            }
        } else {
            let mut stmt = self.conn.prepare(
                "SELECT id, connection_id, database_name, sql, executed_at,
                        execution_time_ms, row_count, success, error_message
                 FROM query_history
                 ORDER BY executed_at DESC
                 LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![limit_i64], map_history_row)?;
            for row in rows {
                results.push(row??);
            }
        }

        Ok(results)
    }

    pub fn search_query_history(
        &self,
        keyword: &str,
        limit: usize,
    ) -> StorageResult<Vec<QueryHistoryEntry>> {
        let pattern = format!("%{keyword}%");
        let mut stmt = self.conn.prepare(
            "SELECT id, connection_id, database_name, sql, executed_at,
                    execution_time_ms, row_count, success, error_message
             FROM query_history
             WHERE sql LIKE ?1
             ORDER BY executed_at DESC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![pattern, limit as i64], map_history_row)?;
        let mut results = Vec::new();
        for row in rows {
            results.push(row??);
        }
        Ok(results)
    }

    pub fn clear_query_history(&self, connection_id: Option<Uuid>) -> StorageResult<usize> {
        let affected = match connection_id {
            Some(conn_id) => self.conn.execute(
                "DELETE FROM query_history WHERE connection_id = ?1",
                params![conn_id.to_string()],
            )?,
            None => self.conn.execute("DELETE FROM query_history", [])?,
        };
        Ok(affected)
    }

    // -------------------------------------------------------------------------
    // Saved Scripts / Drafts CRUD
    // -------------------------------------------------------------------------

    pub fn save_script(&self, script: &SavedScript) -> StorageResult<()> {
        self.conn.execute(
            "INSERT INTO saved_scripts (
                id, name, connection_id, database_name, sql, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(id) DO UPDATE SET
                name = excluded.name,
                connection_id = excluded.connection_id,
                database_name = excluded.database_name,
                sql = excluded.sql,
                updated_at = excluded.updated_at",
            params![
                script.id.to_string(),
                script.name,
                script.connection_id.map(|id| id.to_string()),
                script.database_name,
                script.sql,
                script.created_at.to_rfc3339(),
                script.updated_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn get_script(&self, id: Uuid) -> StorageResult<Option<SavedScript>> {
        let row = self
            .conn
            .query_row(
                "SELECT id, name, connection_id, database_name, sql, created_at, updated_at
                 FROM saved_scripts
                 WHERE id = ?1",
                params![id.to_string()],
                map_script_row,
            )
            .optional()?;

        match row {
            Some(parsed) => Ok(Some(parsed?)),
            None => Ok(None),
        }
    }

    pub fn list_scripts(&self, connection_id: Option<Uuid>) -> StorageResult<Vec<SavedScript>> {
        let mut results = Vec::new();
        if let Some(conn_id) = connection_id {
            let mut stmt = self.conn.prepare(
                "SELECT id, name, connection_id, database_name, sql, created_at, updated_at
                 FROM saved_scripts
                 WHERE connection_id = ?1
                 ORDER BY updated_at DESC",
            )?;
            let rows = stmt.query_map(params![conn_id.to_string()], map_script_row)?;
            for row in rows {
                results.push(row??);
            }
        } else {
            let mut stmt = self.conn.prepare(
                "SELECT id, name, connection_id, database_name, sql, created_at, updated_at
                 FROM saved_scripts
                 ORDER BY updated_at DESC",
            )?;
            let rows = stmt.query_map([], map_script_row)?;
            for row in rows {
                results.push(row??);
            }
        }
        Ok(results)
    }

    pub fn delete_script(&self, id: Uuid) -> StorageResult<bool> {
        let affected = self.conn.execute(
            "DELETE FROM saved_scripts WHERE id = ?1",
            params![id.to_string()],
        )?;
        Ok(affected > 0)
    }

    // -------------------------------------------------------------------------
    // App Settings Key-Value Store
    // -------------------------------------------------------------------------

    pub fn get_setting(&self, key: &str) -> StorageResult<Option<String>> {
        let value: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM app_settings WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()?;
        Ok(value)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> StorageResult<()> {
        self.conn.execute(
            "INSERT INTO app_settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }
}

fn parse_uuid(s: &str) -> StorageResult<Uuid> {
    Uuid::parse_str(s).map_err(|e| StorageError::InvalidData(format!("invalid uuid '{s}': {e}")))
}

fn parse_rfc3339(s: &str) -> StorageResult<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|e| StorageError::InvalidData(format!("invalid timestamp '{s}': {e}")))
}

fn map_history_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<StorageResult<QueryHistoryEntry>> {
    let id_str: String = row.get(0)?;
    let conn_id_str: Option<String> = row.get(1)?;
    let database_name: Option<String> = row.get(2)?;
    let sql: String = row.get(3)?;
    let executed_at_str: String = row.get(4)?;
    let execution_time_ms: i64 = row.get(5)?;
    let row_count: Option<i64> = row.get(6)?;
    let success_int: i64 = row.get(7)?;
    let error_message: Option<String> = row.get(8)?;

    Ok((|| {
        Ok(QueryHistoryEntry {
            id: parse_uuid(&id_str)?,
            connection_id: conn_id_str.as_deref().map(parse_uuid).transpose()?,
            database_name,
            sql,
            executed_at: parse_rfc3339(&executed_at_str)?,
            execution_time_ms: execution_time_ms.max(0) as u64,
            row_count: row_count.map(|c| c.max(0) as usize),
            success: success_int != 0,
            error_message,
        })
    })())
}

fn map_script_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<StorageResult<SavedScript>> {
    let id_str: String = row.get(0)?;
    let name: String = row.get(1)?;
    let conn_id_str: Option<String> = row.get(2)?;
    let database_name: Option<String> = row.get(3)?;
    let sql: String = row.get(4)?;
    let created_at_str: String = row.get(5)?;
    let updated_at_str: String = row.get(6)?;

    Ok((|| {
        Ok(SavedScript {
            id: parse_uuid(&id_str)?,
            name,
            connection_id: conn_id_str.as_deref().map(parse_uuid).transpose()?,
            database_name,
            sql,
            created_at: parse_rfc3339(&created_at_str)?,
            updated_at: parse_rfc3339(&updated_at_str)?,
        })
    })())
}
