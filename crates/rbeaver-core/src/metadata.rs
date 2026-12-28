use serde::{Deserialize, Serialize};

/// Metadata describing a database / schema in the navigator tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatabaseInfo {
    pub name: String,
    pub charset: Option<String>,
    pub collation: Option<String>,
    pub owner: Option<String>,
    pub size_bytes: Option<u64>,
}

/// Metadata describing a table (populated lazily on database expand / object viewer).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableInfo {
    pub schema: String,
    pub name: String,
    pub engine: Option<String>,
    pub auto_increment: Option<u64>,
    pub row_estimate: Option<u64>,
    pub data_length: Option<u64>,
    pub index_length: Option<u64>,
    pub collation: Option<String>,
    pub comment: Option<String>,
}

/// Metadata describing a view or materialized view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewInfo {
    pub schema: String,
    pub name: String,
    pub definition: Option<String>,
    pub is_materialized: bool,
}

/// Metadata describing a table column definition (used by navigator, autocomplete, and Table Designer).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnDefinition {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    pub default_value: Option<String>,
    pub is_primary_key: bool,
    pub is_auto_increment: bool,
    pub extra: Option<String>,
    pub comment: Option<String>,
    pub ordinal_position: u32,
}

/// Metadata describing a table index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexInfo {
    pub name: String,
    pub table_name: String,
    pub columns: Vec<String>,
    pub is_unique: bool,
    pub is_primary: bool,
    pub index_type: Option<String>,
    pub comment: Option<String>,
}

/// Metadata describing a foreign key constraint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForeignKeyInfo {
    pub name: String,
    pub table_name: String,
    pub columns: Vec<String>,
    pub referenced_schema: Option<String>,
    pub referenced_table: String,
    pub referenced_columns: Vec<String>,
    pub on_update: Option<String>,
    pub on_delete: Option<String>,
}

/// Metadata describing a database trigger.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriggerInfo {
    pub name: String,
    pub table_name: String,
    pub timing: String,
    pub event: String,
    pub definition: Option<String>,
}

/// Kind of stored routine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutineKind {
    Procedure,
    Function,
}

/// Metadata describing a stored procedure or function.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutineInfo {
    pub schema: String,
    pub name: String,
    pub kind: RoutineKind,
    pub return_type: Option<String>,
    pub definition: Option<String>,
}

/// Metadata describing a sequence (PostgreSQL / MariaDB).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SequenceInfo {
    pub schema: String,
    pub name: String,
    pub start_value: Option<i64>,
    pub increment_by: Option<i64>,
    pub min_value: Option<i64>,
    pub max_value: Option<i64>,
    pub current_value: Option<i64>,
}

/// Metadata describing a scheduled event (MySQL / MariaDB).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventInfo {
    pub schema: String,
    pub name: String,
    pub status: Option<String>,
    pub schedule: Option<String>,
    pub definition: Option<String>,
}

/// Metadata describing a table CHECK constraint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckConstraintInfo {
    pub name: String,
    pub table_name: String,
    pub expression: String,
}
