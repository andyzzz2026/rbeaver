//! Inline Data Grid editing state (`EditBuffer`), editability/PK safety checks,
//! value parsing/formatting helpers (JSON, Hex dump), and DML diff generation.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use bytes::Bytes;
use compact_str::CompactString;

use crate::config::EngineKind;
use crate::error::CoreResult;
use crate::result::{CellValue, ColumnMeta, ColumnType, ResultBatch};
use crate::schema_diff::{RowDmlOp, generate_dml_for_engine};

/// Maximum number of bytes rendered in the Value Inspector Hex dump to prevent UI stalls.
pub const MAX_HEX_DUMP_BYTES: usize = 64 * 1024;

/// Maximum binary payload size (in bytes) allowed for inline / text hex editing.
pub const MAX_INLINE_BINARY_EDIT_BYTES: usize = 64 * 1024;

/// Prefix emitted by driver fallbacks when a column value could not be decoded as human-readable text.
pub const UNSUPPORTED_BINARY_FALLBACK_PREFIX: &str = "[binary:";

/// Returns a human-readable reason if a specific cell/column should not be edited inline
/// (even on an otherwise editable table), preventing data corruption or UI stalls.
pub fn cell_edit_block_reason(meta: &ColumnMeta, value: &CellValue) -> Option<String> {
    if meta.raw_type_name.eq_ignore_ascii_case("GEOMETRY") {
        return Some(
            "Editing GEOMETRY / Spatial columns is not yet supported (requires ST_GeomFromText/WKB)"
                .to_string(),
        );
    }
    if let CellValue::Bytes(b) = value
        && b.len() > MAX_INLINE_BINARY_EDIT_BYTES
    {
        return Some(format!(
            "Binary value is too large to edit inline ({} bytes; max {} bytes)",
            b.len(),
            MAX_INLINE_BINARY_EDIT_BYTES
        ));
    }
    if let CellValue::Text(s) = value
        && s.starts_with(UNSUPPORTED_BINARY_FALLBACK_PREFIX)
    {
        return Some(format!(
            "Editing unsupported binary-encoded '{}' column is not yet supported",
            meta.raw_type_name
        ));
    }
    None
}

/// Why a result grid cannot be edited inline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadOnlyReason {
    ReadOnlyConnection,
    NoColumns,
    UnknownSourceTable,
    MultipleTables(Vec<String>),
    NoPrimaryKey,
}

impl ReadOnlyReason {
    /// Human-readable tooltip explaining why inline editing is disabled.
    pub fn tooltip(&self) -> String {
        match self {
            Self::ReadOnlyConnection => {
                "Read-only connection — inline editing is disabled".to_string()
            }
            Self::NoColumns => "Result set has no columns".to_string(),
            Self::UnknownSourceTable => {
                "No single base table identified for this result set".to_string()
            }
            Self::MultipleTables(tables) => format!(
                "Result set spans multiple tables ({}) — inline editing requires a single base table",
                tables.join(", ")
            ),
            Self::NoPrimaryKey => "No Primary Key found for result set".to_string(),
        }
    }
}

/// Verified single-table target with Primary Key columns for safe inline editing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditableTarget {
    pub schema: Option<String>,
    pub table: String,
    pub pk_column_indices: Vec<usize>,
}

/// Result of evaluating whether a `ResultBatch` can be safely edited inline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GridEditability {
    Editable(EditableTarget),
    ReadOnly(ReadOnlyReason),
}

impl GridEditability {
    pub fn is_editable(&self) -> bool {
        matches!(self, Self::Editable(_))
    }

    pub fn target(&self) -> Option<&EditableTarget> {
        match self {
            Self::Editable(t) => Some(t),
            Self::ReadOnly(_) => None,
        }
    }

    pub fn read_only_tooltip(&self) -> Option<String> {
        match self {
            Self::Editable(_) => None,
            Self::ReadOnly(reason) => Some(reason.tooltip()),
        }
    }
}

/// Checks whether a result set can be edited inline:
/// 1. Connection must NOT be `read_only`.
/// 2. Result columns must map to a single base table (`source_table`).
/// 3. At least one column must be marked `is_primary_key == true`.
pub fn check_grid_editability(
    batch: &ResultBatch,
    read_only: bool,
    fallback_schema: Option<&str>,
) -> GridEditability {
    if read_only {
        return GridEditability::ReadOnly(ReadOnlyReason::ReadOnlyConnection);
    }
    if batch.columns.is_empty() {
        return GridEditability::ReadOnly(ReadOnlyReason::NoColumns);
    }

    let mut tables: Vec<String> = Vec::new();
    let mut schema: Option<String> = None;
    let mut pk_indices: Vec<usize> = Vec::new();

    for (idx, col) in batch.columns.iter().enumerate() {
        if let Some(tbl) = col.source_table.as_deref().filter(|s| !s.is_empty())
            && !tables.iter().any(|t| t.eq_ignore_ascii_case(tbl))
        {
            tables.push(tbl.to_string());
        }
        if schema.is_none()
            && let Some(sch) = col.source_schema.as_deref().filter(|s| !s.is_empty())
        {
            schema = Some(sch.to_string());
        }
        if col.is_primary_key {
            pk_indices.push(idx);
        }
    }

    if tables.is_empty() {
        return GridEditability::ReadOnly(ReadOnlyReason::UnknownSourceTable);
    }
    if tables.len() > 1 {
        return GridEditability::ReadOnly(ReadOnlyReason::MultipleTables(tables));
    }
    if pk_indices.is_empty() {
        return GridEditability::ReadOnly(ReadOnlyReason::NoPrimaryKey);
    }

    let resolved_schema = schema.or_else(|| {
        fallback_schema
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    });

    GridEditability::Editable(EditableTarget {
        schema: resolved_schema,
        table: tables.remove(0),
        pk_column_indices: pk_indices,
    })
}

/// Identifies whether a displayed row index belongs to the original `ResultBatch`
/// or to the staged `inserted_rows` buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayRowRef {
    Existing(usize),
    Inserted(usize),
}

/// Summary counts of staged edits in an [`EditBuffer`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EditSummary {
    pub updated_rows: usize,
    pub inserted_rows: usize,
    pub deleted_rows: usize,
    pub modified_cells: usize,
}

impl EditSummary {
    pub fn total_statements(&self) -> usize {
        self.updated_rows + self.inserted_rows + self.deleted_rows
    }

    pub fn is_empty(&self) -> bool {
        self.total_statements() == 0
    }
}

/// In-memory staged change overlay layered on top of an immutable `Arc<ResultBatch>`.
///
/// Supports:
/// - Cell edits (auto-clearing dirty status when reverted to the original value)
/// - Adding / duplicating rows
/// - Marking existing rows for deletion (or removing newly inserted rows immediately)
/// - Generating deterministic `UPDATE` / `INSERT` / `DELETE` DML operations keyed by PK
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EditBuffer {
    /// Modified cells on existing rows: `(existing_row_idx, col_idx) -> new CellValue`.
    pub modified_cells: BTreeMap<(usize, usize), CellValue>,
    /// Existing row indices marked for deletion.
    pub deleted_rows: BTreeSet<usize>,
    /// Newly inserted / duplicated rows appended after `batch.row_count`.
    pub inserted_rows: Vec<Vec<CellValue>>,
}

impl EditBuffer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Total number of rows to display (original batch rows + staged inserted rows).
    pub fn total_display_rows(&self, batch: &ResultBatch) -> usize {
        batch.row_count + self.inserted_rows.len()
    }

    /// Resolves a displayed row index into either an existing batch row or an inserted row.
    pub fn resolve_row(&self, batch: &ResultBatch, display_row: usize) -> Option<DisplayRowRef> {
        if display_row < batch.row_count {
            Some(DisplayRowRef::Existing(display_row))
        } else {
            let ins_idx = display_row - batch.row_count;
            if ins_idx < self.inserted_rows.len() {
                Some(DisplayRowRef::Inserted(ins_idx))
            } else {
                None
            }
        }
    }

    /// Returns the effective cell value (staged override if present, else original batch value).
    pub fn effective_cell(
        &self,
        batch: &ResultBatch,
        display_row: usize,
        col: usize,
    ) -> Option<CellValue> {
        match self.resolve_row(batch, display_row)? {
            DisplayRowRef::Existing(row) => {
                if let Some(val) = self.modified_cells.get(&(row, col)) {
                    Some(val.clone())
                } else {
                    batch.get_cell(row, col)
                }
            }
            DisplayRowRef::Inserted(ins_idx) => self
                .inserted_rows
                .get(ins_idx)
                .and_then(|r| r.get(col))
                .cloned(),
        }
    }

    /// Returns true if `(display_row, col)` has a staged modification.
    pub fn is_cell_dirty(&self, batch: &ResultBatch, display_row: usize, col: usize) -> bool {
        match self.resolve_row(batch, display_row) {
            Some(DisplayRowRef::Existing(row)) => self.modified_cells.contains_key(&(row, col)),
            Some(DisplayRowRef::Inserted(_)) => true,
            None => false,
        }
    }

    /// Returns true if `display_row` is a newly inserted row.
    pub fn is_row_inserted(&self, batch: &ResultBatch, display_row: usize) -> bool {
        matches!(
            self.resolve_row(batch, display_row),
            Some(DisplayRowRef::Inserted(_))
        )
    }

    /// Returns true if `display_row` is an existing row marked for deletion.
    pub fn is_row_deleted(&self, batch: &ResultBatch, display_row: usize) -> bool {
        matches!(
            self.resolve_row(batch, display_row),
            Some(DisplayRowRef::Existing(row)) if self.deleted_rows.contains(&row)
        )
    }

    /// Stages a new value for `(display_row, col)`.
    /// For existing rows, if `value` equals the original batch value, the dirty entry is removed.
    pub fn set_cell(
        &mut self,
        batch: &ResultBatch,
        display_row: usize,
        col: usize,
        value: CellValue,
    ) -> bool {
        if col >= batch.columns.len() {
            return false;
        }
        match self.resolve_row(batch, display_row) {
            Some(DisplayRowRef::Existing(row)) => {
                let original = batch.get_cell(row, col).unwrap_or(CellValue::Null);
                if original == value {
                    self.modified_cells.remove(&(row, col));
                } else {
                    self.modified_cells.insert((row, col), value);
                }
                true
            }
            Some(DisplayRowRef::Inserted(ins_idx)) => {
                if let Some(row_vals) = self.inserted_rows.get_mut(ins_idx)
                    && let Some(slot) = row_vals.get_mut(col)
                {
                    *slot = value;
                    return true;
                }
                false
            }
            None => false,
        }
    }

    /// Appends a new empty row (all `NULL`) and returns its `display_row` index.
    pub fn add_empty_row(&mut self, batch: &ResultBatch) -> usize {
        let new_row = vec![CellValue::Null; batch.columns.len()];
        self.inserted_rows.push(new_row);
        batch.row_count + self.inserted_rows.len() - 1
    }

    /// Duplicates `display_row` (using its effective values) as a new inserted row
    /// and returns the new `display_row` index.
    pub fn duplicate_row(&mut self, batch: &ResultBatch, display_row: usize) -> Option<usize> {
        self.resolve_row(batch, display_row)?;
        let mut cloned = Vec::with_capacity(batch.columns.len());
        for col in 0..batch.columns.len() {
            let val = self
                .effective_cell(batch, display_row, col)
                .unwrap_or(CellValue::Null);
            cloned.push(val);
        }
        self.inserted_rows.push(cloned);
        Some(batch.row_count + self.inserted_rows.len() - 1)
    }

    /// Toggles deletion on an existing row, or immediately removes a newly inserted row.
    /// Returns `true` if a row was removed from `inserted_rows`.
    pub fn toggle_delete_row(&mut self, batch: &ResultBatch, display_row: usize) -> bool {
        match self.resolve_row(batch, display_row) {
            Some(DisplayRowRef::Existing(row)) => {
                if !self.deleted_rows.remove(&row) {
                    self.deleted_rows.insert(row);
                }
                false
            }
            Some(DisplayRowRef::Inserted(ins_idx)) => {
                self.inserted_rows.remove(ins_idx);
                true
            }
            None => false,
        }
    }

    /// Returns `true` if any cell edit, row insertion, or row deletion is staged.
    pub fn has_changes(&self) -> bool {
        !self.modified_cells.is_empty()
            || !self.deleted_rows.is_empty()
            || !self.inserted_rows.is_empty()
    }

    /// Computes summary counts of staged operations (excluding updates on rows also marked deleted).
    pub fn summary(&self) -> EditSummary {
        let mut updated_row_set = BTreeSet::new();
        let mut active_modified_cells = 0usize;
        for &(row, _col) in self.modified_cells.keys() {
            if !self.deleted_rows.contains(&row) {
                updated_row_set.insert(row);
                active_modified_cells += 1;
            }
        }
        EditSummary {
            updated_rows: updated_row_set.len(),
            inserted_rows: self.inserted_rows.len(),
            deleted_rows: self.deleted_rows.len(),
            modified_cells: active_modified_cells,
        }
    }

    /// Discards all staged changes.
    pub fn clear(&mut self) {
        self.modified_cells.clear();
        self.deleted_rows.clear();
        self.inserted_rows.clear();
    }

    /// Converts all staged edits into deterministic [`RowDmlOp`] items keyed by Primary Key.
    ///
    /// Order:
    /// 1. `UPDATE` for modified existing rows (not deleted), keyed by original PK values.
    /// 2. `INSERT` for newly inserted rows (omitting `NULL` PK columns when non-PK values exist).
    /// 3. `DELETE` for existing rows marked for deletion, keyed by original PK values.
    pub fn to_dml_ops(
        &self,
        batch: &ResultBatch,
        target: &EditableTarget,
    ) -> CoreResult<Vec<RowDmlOp>> {
        let mut ops = Vec::new();

        // 1. Group updates by existing row index (skip rows marked deleted)
        let mut updates_by_row: BTreeMap<usize, Vec<(String, CellValue)>> = BTreeMap::new();
        for (&(row, col), val) in &self.modified_cells {
            if self.deleted_rows.contains(&row) {
                continue;
            }
            if let Some(meta) = batch.columns.get(col) {
                updates_by_row
                    .entry(row)
                    .or_default()
                    .push((meta.effective_column_name().to_string(), val.clone()));
            }
        }

        for (row, changes) in updates_by_row {
            let key_columns = extract_pk_values(batch, row, &target.pk_column_indices);
            ops.push(RowDmlOp::Update {
                key_columns,
                changes,
            });
        }

        // 2. Inserts
        for row_vals in &self.inserted_rows {
            let mut values = Vec::with_capacity(batch.columns.len());
            for (col_idx, meta) in batch.columns.iter().enumerate() {
                let val = row_vals.get(col_idx).cloned().unwrap_or(CellValue::Null);
                // Omit NULL PK columns so AUTO_INCREMENT / SERIAL defaults work cleanly
                if meta.is_primary_key && val.is_null() {
                    continue;
                }
                values.push((meta.effective_column_name().to_string(), val));
            }
            // Fallback: if every column was a NULL PK, include all columns so INSERT is valid
            if values.is_empty() {
                for (col_idx, meta) in batch.columns.iter().enumerate() {
                    let val = row_vals.get(col_idx).cloned().unwrap_or(CellValue::Null);
                    values.push((meta.effective_column_name().to_string(), val));
                }
            }
            ops.push(RowDmlOp::Insert { values });
        }

        // 3. Deletes
        for &row in &self.deleted_rows {
            let key_columns = extract_pk_values(batch, row, &target.pk_column_indices);
            ops.push(RowDmlOp::Delete { key_columns });
        }

        Ok(ops)
    }

    /// Generates dialect-specific DML SQL statements for SQL Preview and execution.
    pub fn generate_preview_sql(
        &self,
        engine: EngineKind,
        batch: &ResultBatch,
        target: &EditableTarget,
    ) -> CoreResult<Vec<String>> {
        let ops = self.to_dml_ops(batch, target)?;
        generate_dml_for_engine(engine, target.schema.as_deref(), &target.table, &ops)
    }
}

fn extract_pk_values(
    batch: &ResultBatch,
    row: usize,
    pk_indices: &[usize],
) -> Vec<(String, CellValue)> {
    pk_indices
        .iter()
        .filter_map(|&col_idx| {
            let meta = batch.columns.get(col_idx)?;
            let val = batch.get_cell(row, col_idx).unwrap_or(CellValue::Null);
            Some((meta.effective_column_name().to_string(), val))
        })
        .collect()
}

/// Parses a user-entered string into a typed [`CellValue`] matching `col_type`.
pub fn parse_cell_input(raw: &str, col_type: ColumnType) -> Result<CellValue, String> {
    match col_type {
        ColumnType::Boolean => {
            let norm = raw.trim().to_ascii_lowercase();
            match norm.as_str() {
                "true" | "t" | "1" | "yes" | "y" => Ok(CellValue::Bool(true)),
                "false" | "f" | "0" | "no" | "n" => Ok(CellValue::Bool(false)),
                _ => Err(format!(
                    "Invalid boolean value '{raw}' (expected true/false/1/0)"
                )),
            }
        }
        ColumnType::Integer => {
            let cleaned = raw.trim().replace(',', "");
            cleaned
                .parse::<i64>()
                .map(CellValue::Int)
                .map_err(|_| format!("Invalid integer value '{raw}'"))
        }
        ColumnType::Float => {
            let cleaned = raw.trim().replace(',', "");
            cleaned
                .parse::<f64>()
                .map(CellValue::Float)
                .map_err(|_| format!("Invalid floating-point value '{raw}'"))
        }
        ColumnType::Binary => parse_hex_bytes(raw).map(CellValue::Bytes),
        ColumnType::Decimal
        | ColumnType::Text
        | ColumnType::Json
        | ColumnType::Date
        | ColumnType::Time
        | ColumnType::DateTime
        | ColumnType::Timestamp
        | ColumnType::Uuid
        | ColumnType::Unknown => Ok(CellValue::Text(CompactString::from(raw))),
    }
}

/// Parses a hex string (`0xDEADBEEF`, `\xDEADBEEF`, or whitespace-separated hex bytes) into [`Bytes`].
pub fn parse_hex_bytes(raw: &str) -> Result<Bytes, String> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .or_else(|| trimmed.strip_prefix("\\x"))
        .or_else(|| trimmed.strip_prefix("\\X"))
        .unwrap_or(trimmed);

    let hex_only: String = stripped
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    if hex_only.len() % 2 != 0 {
        return Err("Hex byte string must have an even number of hex digits".to_string());
    }

    let mut out = Vec::with_capacity(hex_only.len() / 2);
    let bytes = hex_only.as_bytes();
    for pair in bytes.chunks_exact(2) {
        let s = std::str::from_utf8(pair).map_err(|_| "Invalid UTF-8 in hex string".to_string())?;
        let byte =
            u8::from_str_radix(s, 16).map_err(|_| format!("Invalid hex byte '{s}'"))?;
        out.push(byte);
    }
    Ok(Bytes::from(out))
}

/// Formats a [`CellValue`] for display inside the Data Grid, matching `format_cell_for_grid`.
pub fn format_cell_value_for_grid(
    cell: &CellValue,
    col_type: ColumnType,
    thousands_sep: bool,
) -> String {
    match cell {
        CellValue::Null => "[NULL]".to_string(),
        CellValue::Int(v) => {
            if thousands_sep {
                crate::export::format_number_with_separators(&v.to_string())
            } else {
                v.to_string()
            }
        }
        CellValue::Float(v) => {
            let s = v.to_string();
            if thousands_sep {
                crate::export::format_number_with_separators(&s)
            } else {
                s
            }
        }
        CellValue::Text(s) => {
            if thousands_sep && matches!(col_type, ColumnType::Decimal | ColumnType::Integer) {
                crate::export::format_number_with_separators(s)
            } else {
                s.to_string()
            }
        }
        other => other.to_display_string().to_string(),
    }
}

/// Formats raw bytes as a classic 16-byte-per-row hex dump with ASCII sidebar.
/// Payloads larger than [`MAX_HEX_DUMP_BYTES`] are truncated with a summary footer
/// so multi-megabyte BLOBs never stall the UI thread.
pub fn format_hex_dump(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return "(0 bytes)".to_string();
    }
    let truncated = bytes.len() > MAX_HEX_DUMP_BYTES;
    let slice = if truncated {
        &bytes[..MAX_HEX_DUMP_BYTES]
    } else {
        bytes
    };
    let mut out = String::with_capacity(slice.len() * 4 + 96);
    for (row_idx, chunk) in slice.chunks(16).enumerate() {
        let offset = row_idx * 16;
        let _ = write!(&mut out, "{offset:08X}  ");
        for i in 0..16 {
            if i == 8 {
                out.push(' ');
            }
            if let Some(b) = chunk.get(i) {
                let _ = write!(&mut out, "{b:02X} ");
            } else {
                out.push_str("   ");
            }
        }
        out.push_str(" |");
        for &b in chunk {
            let ch = if (0x20..=0x7E).contains(&b) {
                b as char
            } else {
                '.'
            };
            out.push(ch);
        }
        out.push('|');
        if (row_idx + 1) * 16 < slice.len() {
            out.push('\n');
        }
    }
    if truncated {
        let _ = write!(
            &mut out,
            "\n... truncated (showing first {} of {} bytes)",
            MAX_HEX_DUMP_BYTES,
            bytes.len()
        );
    }
    out
}

/// Returns `true` if `raw` looks like a JSON object or array (trimmed starts with `{` or `[`).
pub fn looks_like_json(raw: &str) -> bool {
    let t = raw.trim();
    (t.starts_with('{') && t.ends_with('}')) || (t.starts_with('[') && t.ends_with(']'))
}

/// Attempts to parse and pretty-print a JSON string.
pub fn try_pretty_json(raw: &str) -> Result<String, String> {
    let val: serde_json::Value = serde_json::from_str(raw).map_err(|e| e.to_string())?;
    serde_json::to_string_pretty(&val).map_err(|e| e.to_string())
}
