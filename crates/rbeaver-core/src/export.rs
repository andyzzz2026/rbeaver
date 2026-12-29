use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::config::EngineKind;
use crate::error::{CoreError, CoreResult};
use crate::result::{CellValue, ColumnBuffer, ColumnType, ResultBatch};

/// Supported data export formats for the Result Data Grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportFormat {
    Csv,
    Tsv,
    Json,
    SqlInsert,
    Xml,
}

impl ExportFormat {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Csv => "CSV (.csv)",
            Self::Tsv => "TSV (.tsv)",
            Self::Json => "JSON (.json)",
            Self::SqlInsert => "SQL INSERT (.sql)",
            Self::Xml => "XML (.xml)",
        }
    }

    pub const fn extension(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Tsv => "tsv",
            Self::Json => "json",
            Self::SqlInsert => "sql",
            Self::Xml => "xml",
        }
    }
}

/// Configuration for streaming result-set export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportOptions {
    pub format: ExportFormat,
    /// Include column header row (CSV / TSV).
    pub include_headers: bool,
    /// Text representation for SQL NULL values in CSV / TSV / XML (default `""`, or `"NULL"`).
    pub null_representation: String,
    /// Target table name for `SQL INSERT` statements and XML root element.
    pub table_name: String,
    /// Optional schema/database qualifier for `SQL INSERT` statements.
    pub schema_name: Option<String>,
    /// SQL dialect for identifier quoting and literal formatting in `SQL INSERT`.
    pub engine: EngineKind,
    /// Pretty-print JSON objects on separate lines.
    pub pretty_json: bool,
    /// Optional subset of row indices to export (preserves order without cloning the batch).
    pub row_indices: Option<Vec<usize>>,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            format: ExportFormat::Csv,
            include_headers: true,
            null_representation: String::new(),
            table_name: "exported_table".to_string(),
            schema_name: None,
            engine: EngineKind::PostgreSql,
            pretty_json: true,
            row_indices: None,
        }
    }
}

/// Streams `batch` directly to a file on disk using a `BufWriter` to avoid extra RAM spikes.
/// Returns the number of exported rows.
pub fn export_batch_to_file(
    batch: &ResultBatch,
    options: &ExportOptions,
    path: &Path,
) -> CoreResult<usize> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| CoreError::Io(e.to_string()))?;
    }
    let file = File::create(path).map_err(|e| CoreError::Io(e.to_string()))?;
    let mut writer = BufWriter::with_capacity(64 * 1024, file);
    let count = export_batch_to_writer(batch, options, &mut writer)?;
    writer.flush().map_err(|e| CoreError::Io(e.to_string()))?;
    Ok(count)
}

/// Streams `batch` into any [`Write`] sink in the requested [`ExportFormat`].
/// Returns the number of exported rows.
pub fn export_batch_to_writer<W: Write>(
    batch: &ResultBatch,
    options: &ExportOptions,
    writer: &mut W,
) -> CoreResult<usize> {
    match options.format {
        ExportFormat::Csv => export_delimited(batch, options, b',', writer),
        ExportFormat::Tsv => export_delimited(batch, options, b'\t', writer),
        ExportFormat::Json => export_json(batch, options, writer),
        ExportFormat::SqlInsert => export_sql_insert(batch, options, writer),
        ExportFormat::Xml => export_xml(batch, options, writer),
    }
}

fn selected_rows_iter(batch: &ResultBatch, options: &ExportOptions) -> Vec<usize> {
    match &options.row_indices {
        Some(indices) => indices
            .iter()
            .copied()
            .filter(|&r| r < batch.row_count)
            .collect(),
        None => (0..batch.row_count).collect(),
    }
}

fn export_delimited<W: Write>(
    batch: &ResultBatch,
    options: &ExportOptions,
    delimiter: u8,
    writer: &mut W,
) -> CoreResult<usize> {
    let delim_char = delimiter as char;
    let col_count = batch.columns.len();

    if options.include_headers && col_count > 0 {
        for (c, col) in batch.columns.iter().enumerate() {
            if c > 0 {
                writer
                    .write_all(&[delimiter])
                    .map_err(|e| CoreError::Io(e.to_string()))?;
            }
            write_delimited_field(writer, col.name.as_str(), delim_char)?;
        }
        writer
            .write_all(b"\n")
            .map_err(|e| CoreError::Io(e.to_string()))?;
    }

    let rows = selected_rows_iter(batch, options);
    for row in &rows {
        let row = *row;
        for col in 0..col_count {
            if col > 0 {
                writer
                    .write_all(&[delimiter])
                    .map_err(|e| CoreError::Io(e.to_string()))?;
            }
            match batch.get_cell(row, col) {
                None | Some(CellValue::Null) => {
                    write_delimited_field(writer, &options.null_representation, delim_char)?;
                }
                Some(cell) => {
                    let s = cell.to_display_string();
                    write_delimited_field(writer, s.as_str(), delim_char)?;
                }
            }
        }
        writer
            .write_all(b"\n")
            .map_err(|e| CoreError::Io(e.to_string()))?;
    }

    Ok(rows.len())
}

/// Formats a slice of field values as a single RFC-4180 CSV line (without trailing newline).
pub fn format_csv_row(fields: &[String]) -> String {
    let mut buf = Vec::with_capacity(fields.iter().map(|s| s.len() + 3).sum());
    for (idx, field) in fields.iter().enumerate() {
        if idx > 0 {
            buf.push(b',');
        }
        let _ = write_delimited_field(&mut buf, field, ',');
    }
    String::from_utf8(buf).unwrap_or_default()
}

fn write_delimited_field<W: Write>(writer: &mut W, field: &str, delimiter: char) -> CoreResult<()> {
    let needs_quotes = field.contains(delimiter)
        || field.contains('"')
        || field.contains('\n')
        || field.contains('\r');

    if !needs_quotes {
        writer
            .write_all(field.as_bytes())
            .map_err(|e| CoreError::Io(e.to_string()))?;
        return Ok(());
    }

    writer
        .write_all(b"\"")
        .map_err(|e| CoreError::Io(e.to_string()))?;
    for ch in field.chars() {
        if ch == '"' {
            writer
                .write_all(b"\"\"")
                .map_err(|e| CoreError::Io(e.to_string()))?;
        } else {
            let mut buf = [0u8; 4];
            let encoded = ch.encode_utf8(&mut buf);
            writer
                .write_all(encoded.as_bytes())
                .map_err(|e| CoreError::Io(e.to_string()))?;
        }
    }
    writer
        .write_all(b"\"")
        .map_err(|e| CoreError::Io(e.to_string()))?;
    Ok(())
}

fn export_json<W: Write>(
    batch: &ResultBatch,
    options: &ExportOptions,
    writer: &mut W,
) -> CoreResult<usize> {
    let col_count = batch.columns.len();
    let rows = selected_rows_iter(batch, options);
    writer
        .write_all(if options.pretty_json && !rows.is_empty() {
            b"[\n"
        } else {
            b"["
        })
        .map_err(|e| CoreError::Io(e.to_string()))?;

    for (idx, &row) in rows.iter().enumerate() {
        if idx > 0 {
            writer
                .write_all(if options.pretty_json { b",\n" } else { b"," })
                .map_err(|e| CoreError::Io(e.to_string()))?;
        }
        if options.pretty_json {
            writer
                .write_all(b"  {")
                .map_err(|e| CoreError::Io(e.to_string()))?;
        } else {
            writer
                .write_all(b"{")
                .map_err(|e| CoreError::Io(e.to_string()))?;
        }

        for col in 0..col_count {
            if col > 0 {
                writer
                    .write_all(if options.pretty_json { b", " } else { b"," })
                    .map_err(|e| CoreError::Io(e.to_string()))?;
            }
            serde_json::to_writer(&mut *writer, batch.columns[col].name.as_str())
                .map_err(|e| CoreError::Io(e.to_string()))?;
            writer
                .write_all(if options.pretty_json { b": " } else { b":" })
                .map_err(|e| CoreError::Io(e.to_string()))?;

            match batch.get_cell(row, col) {
                None | Some(CellValue::Null) => {
                    writer
                        .write_all(b"null")
                        .map_err(|e| CoreError::Io(e.to_string()))?;
                }
                Some(CellValue::Bool(b)) => {
                    writer
                        .write_all(if b { b"true" } else { b"false" })
                        .map_err(|e| CoreError::Io(e.to_string()))?;
                }
                Some(CellValue::Int(i)) => {
                    write!(writer, "{i}").map_err(|e| CoreError::Io(e.to_string()))?;
                }
                Some(CellValue::Float(f)) => {
                    if f.is_finite() {
                        write!(writer, "{f}").map_err(|e| CoreError::Io(e.to_string()))?;
                    } else {
                        serde_json::to_writer(&mut *writer, &f.to_string())
                            .map_err(|e| CoreError::Io(e.to_string()))?;
                    }
                }
                Some(CellValue::Text(s)) => {
                    serde_json::to_writer(&mut *writer, s.as_str())
                        .map_err(|e| CoreError::Io(e.to_string()))?;
                }
                Some(CellValue::Bytes(b)) => {
                    let hex = CellValue::Bytes(b).to_display_string();
                    serde_json::to_writer(&mut *writer, hex.as_str())
                        .map_err(|e| CoreError::Io(e.to_string()))?;
                }
            }
        }

        writer
            .write_all(b"}")
            .map_err(|e| CoreError::Io(e.to_string()))?;
    }

    writer
        .write_all(if options.pretty_json && !rows.is_empty() {
            b"\n]\n"
        } else {
            b"]\n"
        })
        .map_err(|e| CoreError::Io(e.to_string()))?;

    Ok(rows.len())
}

fn export_sql_insert<W: Write>(
    batch: &ResultBatch,
    options: &ExportOptions,
    writer: &mut W,
) -> CoreResult<usize> {
    let col_count = batch.columns.len();
    if col_count == 0 {
        return Ok(0);
    }

    let table_name = if options.table_name.trim().is_empty() {
        "exported_table"
    } else {
        options.table_name.trim()
    };
    let qualified_table = options
        .engine
        .quote_qualified(options.schema_name.as_deref(), table_name);

    let cols_sql: String = batch
        .columns
        .iter()
        .map(|c| options.engine.quote_ident(c.effective_column_name()))
        .collect::<Vec<_>>()
        .join(", ");

    let rows = selected_rows_iter(batch, options);
    for &row in &rows {
        write!(writer, "INSERT INTO {qualified_table} ({cols_sql}) VALUES (")
            .map_err(|e| CoreError::Io(e.to_string()))?;
        for col in 0..col_count {
            if col > 0 {
                writer
                    .write_all(b", ")
                    .map_err(|e| CoreError::Io(e.to_string()))?;
            }
            let cell = batch.get_cell(row, col).unwrap_or(CellValue::Null);
            let lit = cell.to_sql_literal(options.engine);
            writer
                .write_all(lit.as_bytes())
                .map_err(|e| CoreError::Io(e.to_string()))?;
        }
        writer
            .write_all(b");\n")
            .map_err(|e| CoreError::Io(e.to_string()))?;
    }

    Ok(rows.len())
}

fn sanitize_xml_tag(name: &str, fallback: &str) -> String {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return fallback.to_string();
    }
    let mut out = String::with_capacity(trimmed.len() + 1);
    for (idx, ch) in trimmed.chars().enumerate() {
        let valid = if idx == 0 {
            ch.is_ascii_alphabetic() || ch == '_'
        } else {
            ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' || ch == '.'
        };
        if valid {
            out.push(ch);
        } else if idx == 0 && ch.is_ascii_digit() {
            out.push('_');
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        fallback.to_string()
    } else {
        out
    }
}

fn write_xml_escaped<W: Write>(writer: &mut W, text: &str) -> CoreResult<()> {
    for ch in text.chars() {
        let escaped = match ch {
            '&' => "&amp;",
            '<' => "&lt;",
            '>' => "&gt;",
            '"' => "&quot;",
            '\'' => "&apos;",
            _ => {
                let mut buf = [0u8; 4];
                let s = ch.encode_utf8(&mut buf);
                writer
                    .write_all(s.as_bytes())
                    .map_err(|e| CoreError::Io(e.to_string()))?;
                continue;
            }
        };
        writer
            .write_all(escaped.as_bytes())
            .map_err(|e| CoreError::Io(e.to_string()))?;
    }
    Ok(())
}

fn export_xml<W: Write>(
    batch: &ResultBatch,
    options: &ExportOptions,
    writer: &mut W,
) -> CoreResult<usize> {
    let root_tag = sanitize_xml_tag(&options.table_name, "exported_table");
    let col_tags: Vec<String> = batch
        .columns
        .iter()
        .map(|c| sanitize_xml_tag(c.name.as_str(), "column"))
        .collect();
    let rows = selected_rows_iter(batch, options);

    writer
        .write_all(b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n")
        .map_err(|e| CoreError::Io(e.to_string()))?;
    writeln!(writer, "<{root_tag}>").map_err(|e| CoreError::Io(e.to_string()))?;

    for &row in &rows {
        writer
            .write_all(b"  <DATA_RECORD>\n")
            .map_err(|e| CoreError::Io(e.to_string()))?;
        for (col, tag) in col_tags.iter().enumerate() {
            match batch.get_cell(row, col) {
                None | Some(CellValue::Null) => {
                    if options.null_representation == "NULL" {
                        writeln!(writer, "    <{tag}>NULL</{tag}>")
                            .map_err(|e| CoreError::Io(e.to_string()))?;
                    } else {
                        writeln!(writer, "    <{tag}/>")
                            .map_err(|e| CoreError::Io(e.to_string()))?;
                    }
                }
                Some(cell) => {
                    let s = cell.to_display_string();
                    write!(writer, "    <{tag}>").map_err(|e| CoreError::Io(e.to_string()))?;
                    write_xml_escaped(writer, s.as_str())?;
                    writeln!(writer, "</{tag}>").map_err(|e| CoreError::Io(e.to_string()))?;
                }
            }
        }
        writer
            .write_all(b"  </DATA_RECORD>\n")
            .map_err(|e| CoreError::Io(e.to_string()))?;
    }

    writeln!(writer, "</{root_tag}>").map_err(|e| CoreError::Io(e.to_string()))?;
    Ok(rows.len())
}

/// Inserts ASCII thousands separators (`,`) into an integer or decimal numeric string.
///
/// Examples: `"203848648"` -> `"203,848,648"`, `"-1234567.89"` -> `"-1,234,567.89"`.
/// Leaves non-numeric or scientific-notation strings unchanged.
pub fn format_number_with_separators(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains(['e', 'E']) {
        return trimmed.to_string();
    }

    let (sign, rest) = if let Some(r) = trimmed.strip_prefix('-') {
        ("-", r)
    } else if let Some(r) = trimmed.strip_prefix('+') {
        ("+", r)
    } else {
        ("", trimmed)
    };

    let (int_part, frac_part) = match rest.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (rest, None),
    };

    if int_part.is_empty() || !int_part.bytes().all(|b| b.is_ascii_digit()) {
        return trimmed.to_string();
    }
    if let Some(f) = frac_part
        && !f.bytes().all(|b| b.is_ascii_digit())
    {
        return trimmed.to_string();
    }

    if int_part.len() <= 3 {
        return trimmed.to_string();
    }

    let mut out = String::with_capacity(trimmed.len() + int_part.len() / 3);
    out.push_str(sign);
    let len = int_part.len();
    for (idx, b) in int_part.bytes().enumerate() {
        if idx > 0 && (len - idx) % 3 == 0 {
            out.push(',');
        }
        out.push(b as char);
    }
    if let Some(f) = frac_part {
        out.push('.');
        out.push_str(f);
    }
    out
}

/// Formats a single cell for display in the Result Data Grid.
///
/// - `NULL` -> `"[NULL]"`
/// - Numeric columns (`Integer`, `Float`, `Decimal`) get optional thousands separators
/// - Newlines are flattened for crisp single-line grid rendering
pub fn format_cell_for_grid(
    batch: &ResultBatch,
    row: usize,
    col: usize,
    thousands_sep: bool,
) -> String {
    let Some(buffer) = batch.buffers.get(col) else {
        return String::new();
    };
    let col_type = batch
        .columns
        .get(col)
        .map(|c| c.data_type)
        .unwrap_or(ColumnType::Unknown);

    match buffer {
        ColumnBuffer::Bool(v) => match v.get(row) {
            None => String::new(),
            Some(None) => "[NULL]".to_string(),
            Some(Some(true)) => "true".to_string(),
            Some(Some(false)) => "false".to_string(),
        },
        ColumnBuffer::Int(v) => match v.get(row) {
            None => String::new(),
            Some(None) => "[NULL]".to_string(),
            Some(Some(i)) => {
                let s = i.to_string();
                if thousands_sep {
                    format_number_with_separators(&s)
                } else {
                    s
                }
            }
        },
        ColumnBuffer::Float(v) => match v.get(row) {
            None => String::new(),
            Some(None) => "[NULL]".to_string(),
            Some(Some(f)) => {
                let s = f.to_string();
                if thousands_sep {
                    format_number_with_separators(&s)
                } else {
                    s
                }
            }
        },
        ColumnBuffer::Text(v) => match v.get(row) {
            None => String::new(),
            Some(None) => "[NULL]".to_string(),
            Some(Some(s)) => {
                if thousands_sep
                    && matches!(
                        col_type,
                        ColumnType::Decimal | ColumnType::Integer | ColumnType::Float
                    )
                {
                    format_number_with_separators(s.as_str())
                } else if s.contains(['\n', '\r']) {
                    s.replace("\r\n", " ↵ ").replace(['\n', '\r'], " ↵ ")
                } else {
                    s.to_string()
                }
            }
        },
        ColumnBuffer::Bytes(v) => match v.get(row) {
            None => String::new(),
            Some(None) => "[NULL]".to_string(),
            Some(Some(b)) => CellValue::Bytes(b.clone()).to_display_string().to_string(),
        },
    }
}

/// Returns whether a column type should be right-aligned in the Data Grid.
pub const fn is_numeric_column_type(col_type: ColumnType) -> bool {
    matches!(
        col_type,
        ColumnType::Integer | ColumnType::Float | ColumnType::Decimal
    )
}

/// Computes character widths for each column in aligned plain-text (`Text`) mode,
/// sampling up to `sample_rows` rows to stay O(1) even on 50,000+ row batches.
pub fn compute_text_column_widths(
    batch: &ResultBatch,
    sample_rows: usize,
    max_col_width: usize,
    thousands_sep: bool,
) -> Vec<usize> {
    let mut widths: Vec<usize> = batch
        .columns
        .iter()
        .map(|c| c.name.chars().count().clamp(4, max_col_width))
        .collect();

    let rows_to_check = batch.row_count.min(sample_rows);
    for row in 0..rows_to_check {
        for (col, w) in widths.iter_mut().enumerate() {
            let text = format_cell_for_grid(batch, row, col, thousands_sep);
            let len = text.chars().count().min(max_col_width);
            if len > *w {
                *w = len;
            }
        }
    }
    widths
}

/// Formats a single row (or header) as an aligned pipe-delimited plain-text line.
pub fn format_aligned_text_line(
    cells: &[String],
    widths: &[usize],
    right_align: &[bool],
) -> String {
    let mut out = String::new();
    out.push('|');
    for (idx, width) in widths.iter().enumerate() {
        let val = cells.get(idx).map(String::as_str).unwrap_or("");
        let char_len = val.chars().count();
        let display: String = if char_len > *width && *width > 1 {
            let mut s: String = val.chars().take(*width - 1).collect();
            s.push('…');
            s
        } else {
            val.to_string()
        };
        let disp_len = display.chars().count();
        let pad = width.saturating_sub(disp_len);

        out.push(' ');
        if right_align.get(idx).copied().unwrap_or(false) {
            for _ in 0..pad {
                out.push(' ');
            }
            out.push_str(&display);
        } else {
            out.push_str(&display);
            for _ in 0..pad {
                out.push(' ');
            }
        }
        out.push_str(" |");
    }
    out
}

/// Formats the horizontal separator line for `Text` view mode (`+-----+------+`).
pub fn format_aligned_text_separator(widths: &[usize]) -> String {
    let mut out = String::new();
    out.push('+');
    for width in widths {
        for _ in 0..(*width + 2) {
            out.push('-');
        }
        out.push('+');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::result::ColumnMeta;

    fn sample_batch() -> ResultBatch {
        let cols = vec![
            ColumnMeta::simple("id", ColumnType::Integer, "INT"),
            ColumnMeta::simple("title", ColumnType::Text, "VARCHAR(100)"),
            ColumnMeta::simple("note", ColumnType::Text, "TEXT"),
            ColumnMeta::simple("1bad tag!", ColumnType::Text, "TEXT"),
        ];
        let mut batch = ResultBatch::new(cols, 3);
        batch
            .push_row(vec![
                CellValue::Int(1),
                CellValue::Text("A & B <C> \"D\" 'E'".into()),
                CellValue::Null,
                CellValue::Text("x".into()),
            ])
            .unwrap();
        batch
            .push_row(vec![
                CellValue::Int(2),
                CellValue::Text("Second".into()),
                CellValue::Text("ok".into()),
                CellValue::Text("y".into()),
            ])
            .unwrap();
        batch
            .push_row(vec![
                CellValue::Int(3),
                CellValue::Text("Third".into()),
                CellValue::Null,
                CellValue::Text("z".into()),
            ])
            .unwrap();
        batch
    }

    #[test]
    fn exports_xml_with_escaping_nulls_and_sanitized_tags() {
        let batch = sample_batch();
        let opts = ExportOptions {
            format: ExportFormat::Xml,
            table_name: "booking_reference".to_string(),
            row_indices: Some(vec![0, 2]),
            ..Default::default()
        };
        let mut buf = Vec::new();
        let count = export_batch_to_writer(&batch, &opts, &mut buf).unwrap();
        assert_eq!(count, 2);
        let xml = String::from_utf8(buf).unwrap();
        assert!(xml.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<booking_reference>\n"));
        assert!(xml.contains("<title>A &amp; B &lt;C&gt; &quot;D&quot; &apos;E&apos;</title>"));
        assert!(xml.contains("<note/>"));
        assert!(xml.contains("<_1bad_tag_>x</_1bad_tag_>"));
        assert!(!xml.contains("Second"));
        assert!(xml.ends_with("</booking_reference>\n"));
    }

    #[test]
    fn exports_xml_null_as_literal_when_configured() {
        let batch = sample_batch();
        let opts = ExportOptions {
            format: ExportFormat::Xml,
            table_name: "items".to_string(),
            null_representation: "NULL".to_string(),
            row_indices: Some(vec![0]),
            ..Default::default()
        };
        let mut buf = Vec::new();
        export_batch_to_writer(&batch, &opts, &mut buf).unwrap();
        let xml = String::from_utf8(buf).unwrap();
        assert!(xml.contains("<note>NULL</note>"));
    }

    #[test]
    fn filters_rows_for_csv_json_and_sql_insert() {
        let batch = sample_batch();

        let csv_opts = ExportOptions {
            format: ExportFormat::Csv,
            row_indices: Some(vec![0, 2, 999]),
            ..Default::default()
        };
        let mut csv_buf = Vec::new();
        let csv_count = export_batch_to_writer(&batch, &csv_opts, &mut csv_buf).unwrap();
        assert_eq!(csv_count, 2);
        let csv = String::from_utf8(csv_buf).unwrap();
        assert!(csv.contains("Third"));
        assert!(!csv.contains("Second"));

        let json_opts = ExportOptions {
            format: ExportFormat::Json,
            row_indices: Some(vec![1]),
            ..Default::default()
        };
        let mut json_buf = Vec::new();
        let json_count = export_batch_to_writer(&batch, &json_opts, &mut json_buf).unwrap();
        assert_eq!(json_count, 1);
        let json = String::from_utf8(json_buf).unwrap();
        assert!(json.contains("\"Second\""));
        assert!(!json.contains("Third"));

        let sql_opts = ExportOptions {
            format: ExportFormat::SqlInsert,
            table_name: "items".to_string(),
            engine: EngineKind::MySql,
            row_indices: Some(vec![2]),
            ..Default::default()
        };
        let mut sql_buf = Vec::new();
        let sql_count = export_batch_to_writer(&batch, &sql_opts, &mut sql_buf).unwrap();
        assert_eq!(sql_count, 1);
        let sql = String::from_utf8(sql_buf).unwrap();
        assert!(sql.contains("Third"));
        assert!(!sql.contains("Second"));
    }

    #[test]
    fn formats_single_csv_row_rfc4180() {
        let fields = vec![
            "42".to_string(),
            "hello, world".to_string(),
            "say \"hi\"".to_string(),
            String::new(),
            "line1\nline2".to_string(),
        ];
        assert_eq!(
            format_csv_row(&fields),
            "42,\"hello, world\",\"say \"\"hi\"\"\",,\"line1\nline2\""
        );
    }
}
