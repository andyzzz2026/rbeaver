use bytes::Bytes;
use compact_str::{CompactString, ToCompactString};
use serde::{Deserialize, Serialize};
use std::mem::size_of;

use crate::config::EngineKind;
use crate::error::{CoreError, CoreResult};

/// Normalized logical column type across SQL engines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColumnType {
    Boolean,
    Integer,
    Float,
    Decimal,
    Text,
    Json,
    Binary,
    Date,
    Time,
    DateTime,
    Timestamp,
    Uuid,
    Unknown,
}

/// Column metadata returned alongside a query result set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnMeta {
    /// Display name (or alias) shown in the grid header.
    pub name: CompactString,
    /// Underlying table column name (used for server-side `ORDER BY` and inline `UPDATE`).
    pub original_name: Option<CompactString>,
    /// Source table name if reported by the database driver.
    pub source_table: Option<CompactString>,
    /// Source schema/database name if reported by the database driver.
    pub source_schema: Option<CompactString>,
    /// Normalized column type used to pick the optimal `ColumnBuffer`.
    pub data_type: ColumnType,
    /// Raw engine-specific type name (e.g., `VARCHAR(255)`, `BIGINT UNSIGNED`, `timestamptz`).
    pub raw_type_name: CompactString,
    /// Whether this column is part of the source table's primary key.
    pub is_primary_key: bool,
    /// Whether this column allows NULL values.
    pub nullable: bool,
}

impl ColumnMeta {
    pub fn simple(
        name: impl Into<CompactString>,
        data_type: ColumnType,
        raw_type_name: impl Into<CompactString>,
    ) -> Self {
        let name = name.into();
        Self {
            original_name: Some(name.clone()),
            name,
            source_table: None,
            source_schema: None,
            data_type,
            raw_type_name: raw_type_name.into(),
            is_primary_key: false,
            nullable: true,
        }
    }

    /// Returns the actual underlying column name when available, falling back to display name.
    pub fn effective_column_name(&self) -> &str {
        self.original_name
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(self.name.as_str())
    }

    pub fn estimated_memory_bytes(&self) -> usize {
        size_of::<Self>()
            + compact_str_heap_bytes(&self.name)
            + self
                .original_name
                .as_ref()
                .map_or(0, compact_str_heap_bytes)
            + self
                .source_table
                .as_ref()
                .map_or(0, compact_str_heap_bytes)
            + self
                .source_schema
                .as_ref()
                .map_or(0, compact_str_heap_bytes)
            + compact_str_heap_bytes(&self.raw_type_name)
    }
}

/// View/edit representation of a single cell value.
#[derive(Debug, Clone, PartialEq)]
pub enum CellValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(CompactString),
    Bytes(Bytes),
}

impl CellValue {
    pub const fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    /// Formats the cell value for grid display.
    /// Binary payloads longer than 64 bytes are truncated with a byte-length suffix.
    pub fn to_display_string(&self) -> CompactString {
        match self {
            Self::Null => CompactString::const_new("NULL"),
            Self::Bool(b) => {
                if *b {
                    CompactString::const_new("true")
                } else {
                    CompactString::const_new("false")
                }
            }
            Self::Int(v) => v.to_compact_string(),
            Self::Float(v) => v.to_compact_string(),
            Self::Text(s) => s.clone(),
            Self::Bytes(b) => format_bytes_preview(b, 64),
        }
    }

    /// Renders a dialect-safe SQL literal for inline edit SQL Preview (`UPDATE` / `INSERT`).
    pub fn to_sql_literal(&self, engine: EngineKind) -> String {
        match self {
            Self::Null => "NULL".to_string(),
            Self::Bool(b) => {
                if *b {
                    "TRUE".to_string()
                } else {
                    "FALSE".to_string()
                }
            }
            Self::Int(v) => v.to_string(),
            Self::Float(v) => {
                if v.is_nan() || v.is_infinite() {
                    format!("'{v}'")
                } else {
                    v.to_string()
                }
            }
            Self::Text(s) => {
                let escaped = match engine {
                    EngineKind::MySql | EngineKind::MariaDb => {
                        s.replace('\\', "\\\\").replace('\'', "''")
                    }
                    EngineKind::PostgreSql => s.replace('\'', "''"),
                };
                format!("'{escaped}'")
            }
            Self::Bytes(b) => {
                let mut hex = String::with_capacity(b.len() * 2 + 6);
                match engine {
                    EngineKind::MySql | EngineKind::MariaDb => {
                        hex.push_str("X'");
                        for byte in b.iter() {
                            use std::fmt::Write;
                            let _ = write!(&mut hex, "{byte:02X}");
                        }
                        hex.push('\'');
                    }
                    EngineKind::PostgreSql => {
                        hex.push_str("'\\x");
                        for byte in b.iter() {
                            use std::fmt::Write;
                            let _ = write!(&mut hex, "{byte:02X}");
                        }
                        hex.push('\'');
                    }
                }
                hex
            }
        }
    }
}

/// Memory-optimized columnar storage for a single column across all rows in a batch.
#[derive(Debug, Clone, PartialEq)]
pub enum ColumnBuffer {
    Bool(Vec<Option<bool>>),
    Int(Vec<Option<i64>>),
    Float(Vec<Option<f64>>),
    Text(Vec<Option<CompactString>>),
    Bytes(Vec<Option<Bytes>>),
}

impl ColumnBuffer {
    pub fn new_for_type(col_type: ColumnType, capacity: usize) -> Self {
        match col_type {
            ColumnType::Boolean => Self::Bool(Vec::with_capacity(capacity)),
            ColumnType::Integer => Self::Int(Vec::with_capacity(capacity)),
            ColumnType::Float => Self::Float(Vec::with_capacity(capacity)),
            ColumnType::Binary => Self::Bytes(Vec::with_capacity(capacity)),
            ColumnType::Decimal
            | ColumnType::Text
            | ColumnType::Json
            | ColumnType::Date
            | ColumnType::Time
            | ColumnType::DateTime
            | ColumnType::Timestamp
            | ColumnType::Uuid
            | ColumnType::Unknown => Self::Text(Vec::with_capacity(capacity)),
        }
    }

    pub fn len(&self) -> usize {
        match self {
            Self::Bool(v) => v.len(),
            Self::Int(v) => v.len(),
            Self::Float(v) => v.len(),
            Self::Text(v) => v.len(),
            Self::Bytes(v) => v.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn push_null(&mut self) {
        match self {
            Self::Bool(v) => v.push(None),
            Self::Int(v) => v.push(None),
            Self::Float(v) => v.push(None),
            Self::Text(v) => v.push(None),
            Self::Bytes(v) => v.push(None),
        }
    }

    /// Appends a `CellValue` to this column buffer.
    /// `Text` buffers gracefully accept any value via its display representation.
    pub fn push_cell(&mut self, value: CellValue) -> CoreResult<()> {
        if matches!(value, CellValue::Null) {
            self.push_null();
            return Ok(());
        }

        match (self, value) {
            (Self::Bool(v), CellValue::Bool(b)) => v.push(Some(b)),
            (Self::Int(v), CellValue::Int(i)) => v.push(Some(i)),
            (Self::Float(v), CellValue::Float(f)) => v.push(Some(f)),
            (Self::Float(v), CellValue::Int(i)) => v.push(Some(i as f64)),
            (Self::Bytes(v), CellValue::Bytes(b)) => v.push(Some(b)),
            (Self::Text(v), CellValue::Text(s)) => v.push(Some(s)),
            (Self::Text(v), other) => v.push(Some(other.to_display_string())),
            (buf, val) => {
                return Err(CoreError::BufferMismatch(format!(
                    "cannot push {:?} into {:?}",
                    val_kind_name(&val),
                    buf.kind_name()
                )));
            }
        }
        Ok(())
    }

    pub fn is_null(&self, row: usize) -> bool {
        match self {
            Self::Bool(v) => matches!(v.get(row), Some(None)),
            Self::Int(v) => matches!(v.get(row), Some(None)),
            Self::Float(v) => matches!(v.get(row), Some(None)),
            Self::Text(v) => matches!(v.get(row), Some(None)),
            Self::Bytes(v) => matches!(v.get(row), Some(None)),
        }
    }

    pub fn get_cell(&self, row: usize) -> Option<CellValue> {
        match self {
            Self::Bool(v) => v.get(row).map(|o| o.map_or(CellValue::Null, CellValue::Bool)),
            Self::Int(v) => v.get(row).map(|o| o.map_or(CellValue::Null, CellValue::Int)),
            Self::Float(v) => v.get(row).map(|o| o.map_or(CellValue::Null, CellValue::Float)),
            Self::Text(v) => v
                .get(row)
                .map(|o| o.as_ref().map_or(CellValue::Null, |s| CellValue::Text(s.clone()))),
            Self::Bytes(v) => v
                .get(row)
                .map(|o| o.as_ref().map_or(CellValue::Null, |b| CellValue::Bytes(b.clone()))),
        }
    }

    /// Zero-copy borrowed text slice for `ColumnBuffer::Text` cells.
    pub fn get_text_ref(&self, row: usize) -> Option<&str> {
        match self {
            Self::Text(v) => v.get(row)?.as_deref(),
            _ => None,
        }
    }

    pub fn format_cell(&self, row: usize) -> Option<CompactString> {
        match self {
            Self::Bool(v) => v.get(row).map(|o| match o {
                None => CompactString::const_new("NULL"),
                Some(true) => CompactString::const_new("true"),
                Some(false) => CompactString::const_new("false"),
            }),
            Self::Int(v) => v.get(row).map(|o| match o {
                None => CompactString::const_new("NULL"),
                Some(i) => i.to_compact_string(),
            }),
            Self::Float(v) => v.get(row).map(|o| match o {
                None => CompactString::const_new("NULL"),
                Some(f) => f.to_compact_string(),
            }),
            Self::Text(v) => v.get(row).map(|o| match o {
                None => CompactString::const_new("NULL"),
                Some(s) => s.clone(),
            }),
            Self::Bytes(v) => v.get(row).map(|o| match o {
                None => CompactString::const_new("NULL"),
                Some(b) => format_bytes_preview(b, 64),
            }),
        }
    }

    /// Releases excess vector capacity after batch streaming finishes.
    pub fn shrink_to_fit(&mut self) {
        match self {
            Self::Bool(v) => v.shrink_to_fit(),
            Self::Int(v) => v.shrink_to_fit(),
            Self::Float(v) => v.shrink_to_fit(),
            Self::Text(v) => v.shrink_to_fit(),
            Self::Bytes(v) => v.shrink_to_fit(),
        }
    }

    /// Estimates total memory usage (allocated vector backing + heap payloads) in bytes.
    pub fn estimated_memory_bytes(&self) -> usize {
        size_of::<Self>()
            + match self {
                Self::Bool(v) => v.capacity() * size_of::<Option<bool>>(),
                Self::Int(v) => v.capacity() * size_of::<Option<i64>>(),
                Self::Float(v) => v.capacity() * size_of::<Option<f64>>(),
                Self::Text(v) => {
                    let vec_bytes = v.capacity() * size_of::<Option<CompactString>>();
                    let heap_bytes: usize = v
                        .iter()
                        .filter_map(|opt| opt.as_ref())
                        .map(compact_str_heap_bytes)
                        .sum();
                    vec_bytes + heap_bytes
                }
                Self::Bytes(v) => {
                    let vec_bytes = v.capacity() * size_of::<Option<Bytes>>();
                    let heap_bytes: usize = v
                        .iter()
                        .filter_map(|opt| opt.as_ref())
                        .map(|b| b.len())
                        .sum();
                    vec_bytes + heap_bytes
                }
            }
    }

    const fn kind_name(&self) -> &'static str {
        match self {
            Self::Bool(_) => "Bool",
            Self::Int(_) => "Int",
            Self::Float(_) => "Float",
            Self::Text(_) => "Text",
            Self::Bytes(_) => "Bytes",
        }
    }
}

const fn val_kind_name(val: &CellValue) -> &'static str {
    match val {
        CellValue::Null => "Null",
        CellValue::Bool(_) => "Bool",
        CellValue::Int(_) => "Int",
        CellValue::Float(_) => "Float",
        CellValue::Text(_) => "Text",
        CellValue::Bytes(_) => "Bytes",
    }
}

fn compact_str_heap_bytes(s: &CompactString) -> usize {
    if s.is_heap_allocated() {
        s.capacity()
    } else {
        0
    }
}

fn format_bytes_preview(bytes: &[u8], max_preview_bytes: usize) -> CompactString {
    use std::fmt::Write;
    let shown = bytes.len().min(max_preview_bytes);
    let mut out = String::with_capacity(2 + shown * 2 + 16);
    out.push_str("0x");
    for b in &bytes[..shown] {
        let _ = write!(&mut out, "{b:02X}");
    }
    if bytes.len() > max_preview_bytes {
        let _ = write!(&mut out, "… ({} bytes)", bytes.len());
    }
    CompactString::from(out)
}

/// Columnar result batch returned by a query execution.
#[derive(Debug, Clone, PartialEq)]
pub struct ResultBatch {
    pub columns: Vec<ColumnMeta>,
    pub buffers: Vec<ColumnBuffer>,
    pub row_count: usize,
    pub has_more: bool,
    pub affected_rows: Option<u64>,
    pub execution_time_ms: u64,
    pub fetch_time_ms: u64,
    pub message: Option<String>,
}

impl ResultBatch {
    pub fn empty() -> Self {
        Self {
            columns: Vec::new(),
            buffers: Vec::new(),
            row_count: 0,
            has_more: false,
            affected_rows: None,
            execution_time_ms: 0,
            fetch_time_ms: 0,
            message: None,
        }
    }

    pub fn from_affected_rows(affected: u64, execution_time_ms: u64) -> Self {
        Self {
            columns: Vec::new(),
            buffers: Vec::new(),
            row_count: 0,
            has_more: false,
            affected_rows: Some(affected),
            execution_time_ms,
            fetch_time_ms: 0,
            message: Some(format!("{affected} row(s) affected")),
        }
    }

    pub fn new(columns: Vec<ColumnMeta>, initial_capacity: usize) -> Self {
        let buffers = columns
            .iter()
            .map(|c| ColumnBuffer::new_for_type(c.data_type, initial_capacity))
            .collect();
        Self {
            columns,
            buffers,
            row_count: 0,
            has_more: false,
            affected_rows: None,
            execution_time_ms: 0,
            fetch_time_ms: 0,
            message: None,
        }
    }

    pub fn push_row(&mut self, values: Vec<CellValue>) -> CoreResult<()> {
        if values.len() != self.buffers.len() {
            return Err(CoreError::BufferMismatch(format!(
                "expected {} column values, got {}",
                self.buffers.len(),
                values.len()
            )));
        }
        for (buf, val) in self.buffers.iter_mut().zip(values.into_iter()) {
            buf.push_cell(val)?;
        }
        self.row_count += 1;
        Ok(())
    }

    pub fn get_cell(&self, row: usize, col: usize) -> Option<CellValue> {
        self.buffers.get(col)?.get_cell(row)
    }

    pub fn is_null(&self, row: usize, col: usize) -> bool {
        self.buffers.get(col).is_some_and(|b| b.is_null(row))
    }

    pub fn format_cell(&self, row: usize, col: usize) -> Option<CompactString> {
        self.buffers.get(col)?.format_cell(row)
    }

    /// Releases excess vector capacity across all columns after streaming completes.
    pub fn shrink_to_fit(&mut self) {
        self.columns.shrink_to_fit();
        for buf in &mut self.buffers {
            buf.shrink_to_fit();
        }
        self.buffers.shrink_to_fit();
    }

    /// Estimates total memory footprint of this result batch in bytes.
    pub fn estimated_memory_bytes(&self) -> usize {
        let meta_bytes: usize = self
            .columns
            .iter()
            .map(ColumnMeta::estimated_memory_bytes)
            .sum();
        let buffer_bytes: usize = self
            .buffers
            .iter()
            .map(ColumnBuffer::estimated_memory_bytes)
            .sum();
        let msg_bytes = self.message.as_ref().map_or(0, String::capacity);
        size_of::<Self>() + meta_bytes + buffer_bytes + msg_bytes
    }
}
