use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// A single executed query entry persisted in local query history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryHistoryEntry {
    pub id: Uuid,
    pub connection_id: Option<Uuid>,
    pub database_name: Option<String>,
    pub sql: String,
    pub executed_at: DateTime<Utc>,
    pub execution_time_ms: u64,
    pub row_count: Option<usize>,
    pub success: bool,
    pub error_message: Option<String>,
}

impl QueryHistoryEntry {
    pub fn success(
        connection_id: Option<Uuid>,
        database_name: Option<String>,
        sql: impl Into<String>,
        execution_time_ms: u64,
        row_count: Option<usize>,
    ) -> Self {
        Self {
            id: Uuid::new_v4(),
            connection_id,
            database_name,
            sql: sql.into(),
            executed_at: Utc::now(),
            execution_time_ms,
            row_count,
            success: true,
            error_message: None,
        }
    }

    pub fn failure(
        connection_id: Option<Uuid>,
        database_name: Option<String>,
        sql: impl Into<String>,
        execution_time_ms: u64,
        error_message: impl Into<String>,
    ) -> Self {
        Self {
            id: Uuid::new_v4(),
            connection_id,
            database_name,
            sql: sql.into(),
            executed_at: Utc::now(),
            execution_time_ms,
            row_count: None,
            success: false,
            error_message: Some(error_message.into()),
        }
    }
}

/// A saved SQL script or editor draft persisted locally.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedScript {
    pub id: Uuid,
    pub name: String,
    pub connection_id: Option<Uuid>,
    pub database_name: Option<String>,
    pub sql: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl SavedScript {
    pub fn new(
        name: impl Into<String>,
        connection_id: Option<Uuid>,
        database_name: Option<String>,
        sql: impl Into<String>,
    ) -> Self {
        let now = Utc::now();
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            connection_id,
            database_name,
            sql: sql.into(),
            created_at: now,
            updated_at: now,
        }
    }
}
