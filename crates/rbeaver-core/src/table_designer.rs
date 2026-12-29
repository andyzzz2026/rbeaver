//! Pure-Rust Table Detail Designer state, diff staging (`TableSchemaBuffer`),
//! and formatting utilities for Columns, Indexes, and Table metadata.

use crate::config::EngineKind;
use crate::error::CoreResult;
use crate::metadata::{ColumnDefinition, IndexInfo};
use crate::schema_diff::{SchemaDiffOp, generate_ddl_for_engine};

/// Visual staging state for a column or index row in the Table Detail Designer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowDiffState {
    Unchanged,
    Added,
    Modified,
    Dropped,
}

/// Column row projected from base server metadata + staged [`SchemaDiffOp`]s.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveColumn {
    /// Original server column name (empty for newly staged columns).
    pub original_name: Option<String>,
    pub column: ColumnDefinition,
    pub state: RowDiffState,
}

/// Index row projected from base server metadata + staged [`SchemaDiffOp`]s.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveIndex {
    pub index: IndexInfo,
    pub state: RowDiffState,
}

/// Compact summary of pending DDL changes in [`TableSchemaBuffer`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SchemaDiffSummary {
    pub added_columns: usize,
    pub modified_columns: usize,
    pub dropped_columns: usize,
    pub added_indexes: usize,
    pub dropped_indexes: usize,
}

impl SchemaDiffSummary {
    pub fn total_ops(self) -> usize {
        self.added_columns
            + self.modified_columns
            + self.dropped_columns
            + self.added_indexes
            + self.dropped_indexes
    }

    pub fn is_empty(self) -> bool {
        self.total_ops() == 0
    }
}

/// Stages pending schema modifications (`SchemaDiffOp`) for a single table
/// without mutating the database until the user previews and persists DDL.
#[derive(Debug, Default, Clone)]
pub struct TableSchemaBuffer {
    ops: Vec<SchemaDiffOp>,
}

impl TableSchemaBuffer {
    pub fn new() -> Self {
        Self { ops: Vec::new() }
    }

    pub fn is_dirty(&self) -> bool {
        !self.ops.is_empty()
    }

    pub fn ops(&self) -> &[SchemaDiffOp] {
        &self.ops
    }

    pub fn clear(&mut self) {
        self.ops.clear();
    }

    pub fn summary(&self) -> SchemaDiffSummary {
        let mut s = SchemaDiffSummary::default();
        for op in &self.ops {
            match op {
                SchemaDiffOp::AddColumn { .. } => s.added_columns += 1,
                SchemaDiffOp::ModifyColumn { .. } => s.modified_columns += 1,
                SchemaDiffOp::DropColumn { .. } => s.dropped_columns += 1,
                SchemaDiffOp::AddIndex { .. } => s.added_indexes += 1,
                SchemaDiffOp::DropIndex { .. } => s.dropped_indexes += 1,
            }
        }
        s
    }

    /// Stages adding a new column. If a staged `AddColumn` with the same name
    /// already exists, it is updated in place.
    pub fn stage_add_column(&mut self, column: ColumnDefinition, after: Option<String>) {
        if let Some(SchemaDiffOp::AddColumn {
            column: existing,
            after: existing_after,
        }) = self.ops.iter_mut().find(|op| {
            matches!(op, SchemaDiffOp::AddColumn { column: c, .. } if c.name == column.name)
        }) {
            *existing = column;
            *existing_after = after;
            return;
        }
        self.ops.push(SchemaDiffOp::AddColumn { column, after });
    }

    /// Stages modifying an existing column.
    /// - If `old_name` refers to a newly staged `AddColumn`, updates that `AddColumn` in place.
    /// - If `old_name` already has a staged `ModifyColumn`, coalesces it.
    /// - If the new definition equals `original` (when provided), cancels the pending modify.
    pub fn stage_modify_column(
        &mut self,
        old_name: String,
        new_column: ColumnDefinition,
        original: Option<&ColumnDefinition>,
    ) {
        // Check if editing a column that was just added in this staging buffer.
        if let Some(SchemaDiffOp::AddColumn { column, .. }) = self.ops.iter_mut().find(|op| {
            matches!(op, SchemaDiffOp::AddColumn { column: c, .. } if c.name == old_name)
        }) {
            *column = new_column;
            return;
        }

        // Check if there is already a ModifyColumn targeting this column.
        if let Some(pos) = self.ops.iter().position(|op| match op {
            SchemaDiffOp::ModifyColumn {
                old_name: orig,
                new_column: cur,
            } => orig == &old_name || cur.name == old_name,
            _ => false,
        }) {
            let root_old_name = match &self.ops[pos] {
                SchemaDiffOp::ModifyColumn { old_name: orig, .. } => orig.clone(),
                _ => old_name,
            };
            if original.is_some_and(|orig| column_defs_equivalent(orig, &new_column)) {
                self.ops.remove(pos);
            } else {
                self.ops[pos] = SchemaDiffOp::ModifyColumn {
                    old_name: root_old_name,
                    new_column,
                };
            }
            return;
        }

        if original.is_some_and(|orig| column_defs_equivalent(orig, &new_column)) {
            return;
        }

        self.ops.push(SchemaDiffOp::ModifyColumn {
            old_name,
            new_column,
        });
    }

    /// Stages dropping a column.
    /// - If the column was newly added in this buffer, simply removes its `AddColumn` op.
    /// - If already staged for drop, toggles (un-drops) it.
    /// - Otherwise removes any pending `ModifyColumn` for it and stages `DropColumn`.
    pub fn stage_drop_column(&mut self, column_name: &str) {
        if let Some(pos) = self.ops.iter().position(|op| {
            matches!(op, SchemaDiffOp::AddColumn { column, .. } if column.name == column_name)
        }) {
            self.ops.remove(pos);
            return;
        }

        if let Some(pos) = self.ops.iter().position(|op| {
            matches!(op, SchemaDiffOp::DropColumn { column_name: name } if name == column_name)
        }) {
            self.ops.remove(pos);
            return;
        }

        // Remove any prior ModifyColumn targeting this column, and drop by its original server name.
        let mut target_name = column_name.to_string();
        if let Some(pos) = self.ops.iter().position(|op| match op {
            SchemaDiffOp::ModifyColumn {
                old_name,
                new_column,
            } => old_name == column_name || new_column.name == column_name,
            _ => false,
        }) {
            if let SchemaDiffOp::ModifyColumn { old_name, .. } = self.ops.remove(pos) {
                target_name = old_name;
            }
        }

        self.ops.push(SchemaDiffOp::DropColumn {
            column_name: target_name,
        });
    }

    /// Stages creating a new index. Replaces any existing staged `AddIndex` with the same name.
    pub fn stage_add_index(&mut self, index: IndexInfo) {
        if let Some(SchemaDiffOp::AddIndex { index: existing }) = self.ops.iter_mut().find(|op| {
            matches!(op, SchemaDiffOp::AddIndex { index: i } if i.name == index.name)
        }) {
            *existing = index;
            return;
        }
        self.ops.push(SchemaDiffOp::AddIndex { index });
    }

    /// Stages dropping an index.
    /// - If the index was newly added in this buffer, removes its `AddIndex` op.
    /// - If already staged for drop, toggles (un-drops) it.
    pub fn stage_drop_index(&mut self, index_name: &str) {
        if let Some(pos) = self.ops.iter().position(|op| {
            matches!(op, SchemaDiffOp::AddIndex { index } if index.name == index_name)
        }) {
            self.ops.remove(pos);
            return;
        }
        if let Some(pos) = self.ops.iter().position(|op| {
            matches!(op, SchemaDiffOp::DropIndex { index_name: name } if name == index_name)
        }) {
            self.ops.remove(pos);
            return;
        }
        self.ops.push(SchemaDiffOp::DropIndex {
            index_name: index_name.to_string(),
        });
    }

    /// Projects base server columns + staged operations into display rows with diff states.
    pub fn effective_columns(&self, base: &[ColumnDefinition]) -> Vec<EffectiveColumn> {
        let mut rows: Vec<EffectiveColumn> = base
            .iter()
            .cloned()
            .map(|col| EffectiveColumn {
                original_name: Some(col.name.clone()),
                column: col,
                state: RowDiffState::Unchanged,
            })
            .collect();

        for op in &self.ops {
            match op {
                SchemaDiffOp::ModifyColumn {
                    old_name,
                    new_column,
                } => {
                    if let Some(entry) = rows
                        .iter_mut()
                        .find(|r| r.original_name.as_deref() == Some(old_name.as_str()))
                    {
                        entry.column = new_column.clone();
                        entry.state = RowDiffState::Modified;
                    }
                }
                SchemaDiffOp::DropColumn { column_name } => {
                    if let Some(entry) = rows
                        .iter_mut()
                        .find(|r| r.original_name.as_deref() == Some(column_name.as_str()))
                    {
                        entry.state = RowDiffState::Dropped;
                    }
                }
                SchemaDiffOp::AddColumn { column, .. } => {
                    rows.push(EffectiveColumn {
                        original_name: None,
                        column: column.clone(),
                        state: RowDiffState::Added,
                    });
                }
                SchemaDiffOp::AddIndex { .. } | SchemaDiffOp::DropIndex { .. } => {}
            }
        }

        rows
    }

    /// Projects base server indexes + staged operations into display rows with diff states.
    pub fn effective_indexes(&self, base: &[IndexInfo]) -> Vec<EffectiveIndex> {
        let mut rows: Vec<EffectiveIndex> = base
            .iter()
            .cloned()
            .map(|idx| EffectiveIndex {
                index: idx,
                state: RowDiffState::Unchanged,
            })
            .collect();

        for op in &self.ops {
            match op {
                SchemaDiffOp::DropIndex { index_name } => {
                    if let Some(entry) = rows.iter_mut().find(|r| r.index.name == *index_name) {
                        entry.state = RowDiffState::Dropped;
                    }
                }
                SchemaDiffOp::AddIndex { index } => {
                    rows.push(EffectiveIndex {
                        index: index.clone(),
                        state: RowDiffState::Added,
                    });
                }
                _ => {}
            }
        }

        rows
    }

    /// Generates dialect-specific DDL statements for all staged operations.
    pub fn generate_preview_sql(
        &self,
        engine: EngineKind,
        schema: Option<&str>,
        table: &str,
    ) -> CoreResult<Vec<String>> {
        generate_ddl_for_engine(engine, schema, table, &self.ops)
    }
}

fn column_defs_equivalent(a: &ColumnDefinition, b: &ColumnDefinition) -> bool {
    a.name == b.name
        && a.data_type.eq_ignore_ascii_case(&b.data_type)
        && a.nullable == b.nullable
        && normalize_opt_str(&a.default_value) == normalize_opt_str(&b.default_value)
        && a.is_auto_increment == b.is_auto_increment
        && normalize_opt_str(&a.comment) == normalize_opt_str(&b.comment)
}

fn normalize_opt_str(val: &Option<String>) -> Option<&str> {
    val.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

/// Formats a byte count into a human-readable string (e.g. `16.0 KB`, `2.4 MB`).
pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.2} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Formats a byte count into a compact sidebar label without spaces:
/// - `< 1 KB`: `512B`
/// - `1 KB .. < 100 KB`: `12.2KB`
/// - `100 KB .. < 1 GB`: `0.4MB`, `2.3MB`, `428.5MB`
/// - `>= 1 GB`: `1.1GB`
pub fn format_compact_size(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: f64 = (KB * KB) as f64;
    const GB: f64 = MB * 1024.0;
    if bytes >= (1024 * 1024 * 1024) {
        format!("{:.1}GB", bytes as f64 / GB)
    } else if bytes >= 100 * KB {
        format!("{:.1}MB", bytes as f64 / MB)
    } else if bytes >= KB {
        format!("{:.1}KB", bytes as f64 / KB as f64)
    } else {
        format!("{bytes}B")
    }
}

/// Splits a SQL type string like `varchar(255)` or `decimal(10,2)` into
/// `(base_type, length_or_precision)`.
pub fn split_data_type_and_length(raw_type: &str) -> (String, String) {
    let trimmed = raw_type.trim();
    if let (Some(open), Some(close)) = (trimmed.find('('), trimmed.rfind(')'))
        && close > open
    {
        let base = trimmed[..open].trim().to_string();
        let len = trimmed[open + 1..close].trim().to_string();
        let tail = trimmed[close + 1..].trim();
        let full_base = if tail.is_empty() {
            base
        } else {
            format!("{base} {tail}")
        };
        return (full_base, len);
    }
    (trimmed.to_string(), String::new())
}

/// Combines a base SQL type and optional length/precision back into a SQL type string.
/// If `base_type` already contains `(...)` or `length` is empty, returns `base_type` trimmed.
pub fn combine_data_type_and_length(base_type: &str, length: &str) -> String {
    let base = base_type.trim();
    let len = length.trim();
    if len.is_empty() || base.contains('(') {
        return base.to_string();
    }
    // Handle trailing modifiers like "int unsigned" -> "int(11) unsigned"
    if let Some((first, rest)) = base.split_once(' ') {
        let rest_trimmed = rest.trim();
        if rest_trimmed.eq_ignore_ascii_case("unsigned")
            || rest_trimmed.eq_ignore_ascii_case("zerofill")
        {
            return format!("{first}({len}) {rest_trimmed}");
        }
    }
    format!("{base}({len})")
}

#[cfg(test)]
mod tests {
    use super::format_compact_size;

    #[test]
    fn format_compact_size_matches_sidebar_thresholds() {
        assert_eq!(format_compact_size(0), "0B");
        assert_eq!(format_compact_size(512), "512B");
        assert_eq!(format_compact_size(1023), "1023B");
        assert_eq!(format_compact_size((12.2_f64 * 1024.0).round() as u64), "12.2KB");
        assert_eq!(format_compact_size(99 * 1024), "99.0KB");
        assert_eq!(format_compact_size(400 * 1024), "0.4MB");
        assert_eq!(
            format_compact_size((2.3_f64 * 1024.0 * 1024.0).round() as u64),
            "2.3MB"
        );
        assert_eq!(
            format_compact_size((1.1_f64 * 1024.0 * 1024.0 * 1024.0).round() as u64),
            "1.1GB"
        );
    }
}
