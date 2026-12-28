//! Pure-Rust EXPLAIN execution plan builder and JSON parser for MySQL/MariaDB and PostgreSQL.

use serde_json::Value;

use crate::config::EngineKind;
use crate::result::{CellValue, ResultBatch};

/// High-level operation class used for color-coding and full-table-scan warnings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanKind {
    IndexScan,
    FullTableScan,
    Join,
    Sort,
    Aggregate,
    Filter,
    Subquery,
    Limit,
    Cte,
    Materialize,
    Other,
}

impl ScanKind {
    pub const fn is_warning(self) -> bool {
        matches!(self, Self::FullTableScan)
    }
}

/// A single node in a normalized execution plan tree.
#[derive(Debug, Clone, PartialEq)]
pub struct ExplainNode {
    pub operation: String,
    pub scan_kind: ScanKind,
    pub relation: Option<String>,
    pub index_name: Option<String>,
    pub access_type: Option<String>,
    pub estimated_rows: Option<f64>,
    pub startup_cost: Option<f64>,
    pub total_cost: Option<f64>,
    pub filtered_pct: Option<f64>,
    pub extra: Vec<String>,
    pub children: Vec<ExplainNode>,
}

/// Flattened row representation for virtualized / scrollable table rendering.
#[derive(Debug, Clone)]
pub struct FlattenedExplainRow<'a> {
    pub depth: usize,
    pub is_last_sibling: bool,
    pub node: &'a ExplainNode,
}

/// Parsed EXPLAIN plan result returned for display in the Explain Plan sub-tab.
#[derive(Debug, Clone, PartialEq)]
pub struct ExplainPlan {
    pub engine: EngineKind,
    pub source_sql: String,
    pub explain_sql: String,
    pub root_nodes: Vec<ExplainNode>,
    pub raw_json: String,
    pub planning_time_ms: Option<f64>,
    pub total_cost: Option<f64>,
    pub has_full_table_scan: bool,
}

impl ExplainPlan {
    pub fn node_count(&self) -> usize {
        fn count(nodes: &[ExplainNode]) -> usize {
            nodes.iter().map(|n| 1 + count(&n.children)).sum()
        }
        count(&self.root_nodes)
    }

    pub fn flatten(&self) -> Vec<FlattenedExplainRow<'_>> {
        fn walk<'a>(
            nodes: &'a [ExplainNode],
            depth: usize,
            out: &mut Vec<FlattenedExplainRow<'a>>,
        ) {
            let last_idx = nodes.len().saturating_sub(1);
            for (idx, node) in nodes.iter().enumerate() {
                out.push(FlattenedExplainRow {
                    depth,
                    is_last_sibling: idx == last_idx,
                    node,
                });
                walk(&node.children, depth + 1, out);
            }
        }
        let mut rows = Vec::new();
        walk(&self.root_nodes, 0, &mut rows);
        rows
    }
}

/// Builds the dialect-appropriate `EXPLAIN` statement without executing mutating work.
pub fn build_explain_sql(sql: &str, engine: EngineKind) -> String {
    let mut trimmed = sql.trim();
    while let Some(without) = trimmed.strip_suffix(';') {
        trimmed = without.trim_end();
    }

    if starts_with_explain_keyword(trimmed) {
        return trimmed.to_string();
    }

    match engine {
        EngineKind::MySql | EngineKind::MariaDb => format!("EXPLAIN FORMAT=JSON {trimmed}"),
        EngineKind::PostgreSql => format!("EXPLAIN (ANALYZE false, FORMAT JSON) {trimmed}"),
    }
}

/// Parses an `EXPLAIN` result [`ResultBatch`] into a normalized [`ExplainPlan`].
pub fn parse_explain_batch(
    engine: EngineKind,
    source_sql: &str,
    explain_sql: &str,
    batch: &ResultBatch,
) -> ExplainPlan {
    let mut text = String::new();
    for row_idx in 0..batch.row_count {
        if let Some(cell) = batch.get_cell(row_idx, 0) {
            let piece = match cell {
                CellValue::Text(s) => s.to_string(),
                CellValue::Bytes(b) => String::from_utf8_lossy(&b).into_owned(),
                other => other.to_display_string().to_string(),
            };
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&piece);
        }
    }
    parse_explain_json(engine, source_sql, explain_sql, &text)
}

/// Parses raw JSON (or fallback plain text) from MySQL/MariaDB or PostgreSQL `EXPLAIN`.
pub fn parse_explain_json(
    engine: EngineKind,
    source_sql: &str,
    explain_sql: &str,
    json_text: &str,
) -> ExplainPlan {
    let trimmed = json_text.trim();
    let parsed_val: Option<Value> = serde_json::from_str(trimmed).ok();
    let raw_json = parsed_val
        .as_ref()
        .and_then(|v| serde_json::to_string_pretty(v).ok())
        .unwrap_or_else(|| json_text.to_string());

    let (root_nodes, planning_time_ms) = match (&parsed_val, engine) {
        (Some(val), EngineKind::PostgreSql) => parse_postgres_root(val),
        (Some(val), EngineKind::MySql | EngineKind::MariaDb) => (parse_mysql_root(val), None),
        (None, _) => (
            vec![ExplainNode {
                operation: "Plan Output (Raw Text)".to_string(),
                scan_kind: ScanKind::Other,
                relation: None,
                index_name: None,
                access_type: None,
                estimated_rows: None,
                startup_cost: None,
                total_cost: None,
                filtered_pct: None,
                extra: if trimmed.is_empty() {
                    Vec::new()
                } else {
                    trimmed.lines().take(20).map(str::to_string).collect()
                },
                children: Vec::new(),
            }],
            None,
        ),
    };

    let has_full_table_scan = root_nodes.iter().any(node_has_full_scan);
    let total_cost = root_nodes.first().and_then(|n| n.total_cost);

    ExplainPlan {
        engine,
        source_sql: source_sql.to_string(),
        explain_sql: explain_sql.to_string(),
        root_nodes,
        raw_json,
        planning_time_ms,
        total_cost,
        has_full_table_scan,
    }
}

fn node_has_full_scan(node: &ExplainNode) -> bool {
    node.scan_kind.is_warning() || node.children.iter().any(node_has_full_scan)
}

// -----------------------------------------------------------------------------
// PostgreSQL EXPLAIN (FORMAT JSON) Parser
// -----------------------------------------------------------------------------

fn parse_postgres_root(val: &Value) -> (Vec<ExplainNode>, Option<f64>) {
    let mut planning_time_ms = None;
    let mut roots = Vec::new();

    if let Some(arr) = val.as_array() {
        for item in arr {
            if planning_time_ms.is_none() {
                planning_time_ms = item.get("Planning Time").and_then(Value::as_f64);
            }
            if let Some(plan) = item.get("Plan") {
                roots.push(parse_postgres_node(plan));
            }
        }
    } else if let Some(plan) = val.get("Plan") {
        planning_time_ms = val.get("Planning Time").and_then(Value::as_f64);
        roots.push(parse_postgres_node(plan));
    }

    if roots.is_empty() {
        roots.push(ExplainNode {
            operation: "PostgreSQL Plan".to_string(),
            scan_kind: ScanKind::Other,
            relation: None,
            index_name: None,
            access_type: None,
            estimated_rows: None,
            startup_cost: None,
            total_cost: None,
            filtered_pct: None,
            extra: Vec::new(),
            children: Vec::new(),
        });
    }

    (roots, planning_time_ms)
}

fn parse_postgres_node(val: &Value) -> ExplainNode {
    let node_type = val
        .get("Node Type")
        .and_then(Value::as_str)
        .unwrap_or("Unknown")
        .to_string();

    let scan_kind = classify_postgres_node(&node_type);

    let relation = val
        .get("Relation Name")
        .and_then(Value::as_str)
        .map(|rel| match val.get("Alias").and_then(Value::as_str) {
            Some(alias) if alias != rel => format!("{rel} ({alias})"),
            _ => rel.to_string(),
        })
        .or_else(|| {
            val.get("CTE Name")
                .and_then(Value::as_str)
                .map(|s| format!("CTE {s}"))
        });

    let index_name = val
        .get("Index Name")
        .and_then(Value::as_str)
        .map(str::to_string);

    let access_type = val
        .get("Scan Direction")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            val.get("Join Type")
                .and_then(Value::as_str)
                .map(|jt| format!("{jt} Join"))
        });

    let estimated_rows = val.get("Plan Rows").and_then(Value::as_f64);
    let startup_cost = val.get("Startup Cost").and_then(Value::as_f64);
    let total_cost = val.get("Total Cost").and_then(Value::as_f64);

    let mut extra = Vec::new();
    for (key, label) in [
        ("Filter", "Filter"),
        ("Index Cond", "Index Cond"),
        ("Hash Cond", "Hash Cond"),
        ("Merge Cond", "Merge Cond"),
        ("Join Filter", "Join Filter"),
        ("Recheck Cond", "Recheck"),
        ("One-Time Filter", "One-Time Filter"),
    ] {
        if let Some(s) = val.get(key).and_then(Value::as_str) {
            extra.push(format!("{label}: {s}"));
        }
    }
    if let Some(sort_key) = val.get("Sort Key").and_then(Value::as_array) {
        let keys: Vec<&str> = sort_key.iter().filter_map(Value::as_str).collect();
        if !keys.is_empty() {
            extra.push(format!("Sort: {}", keys.join(", ")));
        }
    }
    if let Some(group_key) = val.get("Group Key").and_then(Value::as_array) {
        let keys: Vec<&str> = group_key.iter().filter_map(Value::as_str).collect();
        if !keys.is_empty() {
            extra.push(format!("Group: {}", keys.join(", ")));
        }
    }
    if let Some(strategy) = val.get("Strategy").and_then(Value::as_str) {
        extra.push(format!("Strategy: {strategy}"));
    }

    let children = val
        .get("Plans")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().map(parse_postgres_node).collect())
        .unwrap_or_default();

    ExplainNode {
        operation: node_type,
        scan_kind,
        relation,
        index_name,
        access_type,
        estimated_rows,
        startup_cost,
        total_cost,
        filtered_pct: None,
        extra,
        children,
    }
}

fn classify_postgres_node(node_type: &str) -> ScanKind {
    let lower = node_type.to_ascii_lowercase();
    if lower == "seq scan" || lower == "foreign scan" {
        ScanKind::FullTableScan
    } else if lower.contains("index") || lower.contains("bitmap heap scan") {
        ScanKind::IndexScan
    } else if lower.contains("join") || lower.contains("nested loop") {
        ScanKind::Join
    } else if lower.contains("sort") {
        ScanKind::Sort
    } else if lower.contains("aggregate") || lower.contains("group") {
        ScanKind::Aggregate
    } else if lower.contains("limit") {
        ScanKind::Limit
    } else if lower.contains("cte") {
        ScanKind::Cte
    } else if lower.contains("materialize") || lower.contains("hash") {
        ScanKind::Materialize
    } else if lower.contains("subquery") {
        ScanKind::Subquery
    } else {
        ScanKind::Other
    }
}

// -----------------------------------------------------------------------------
// MySQL / MariaDB EXPLAIN FORMAT=JSON Parser
// -----------------------------------------------------------------------------

fn parse_mysql_root(val: &Value) -> Vec<ExplainNode> {
    if let Some(qb) = val.get("query_block") {
        vec![parse_mysql_query_block(qb)]
    } else {
        vec![ExplainNode {
            operation: "MySQL Plan".to_string(),
            scan_kind: ScanKind::Other,
            relation: None,
            index_name: None,
            access_type: None,
            estimated_rows: None,
            startup_cost: None,
            total_cost: None,
            filtered_pct: None,
            extra: Vec::new(),
            children: Vec::new(),
        }]
    }
}

fn parse_mysql_query_block(qb: &Value) -> ExplainNode {
    let select_id = qb
        .get("select_id")
        .and_then(Value::as_u64)
        .map(|id| format!("Query Block #{id}"))
        .unwrap_or_else(|| "Query Block".to_string());

    let query_cost = qb
        .get("cost_info")
        .and_then(|c| c.get("query_cost"))
        .and_then(json_number_as_f64);

    let mut extra = Vec::new();
    if let Some(msg) = qb.get("message").and_then(Value::as_str) {
        extra.push(msg.to_string());
    }

    let mut children = Vec::new();

    if let Some(table) = qb.get("table") {
        children.push(parse_mysql_table(table));
    }
    if let Some(nested) = qb.get("nested_loop").and_then(Value::as_array) {
        for item in nested {
            if let Some(table) = item.get("table") {
                children.push(parse_mysql_table(table));
            }
        }
    }
    if let Some(ordering) = qb.get("ordering_operation") {
        children.push(parse_mysql_wrapper("Sort / ORDER BY", ScanKind::Sort, ordering));
    }
    if let Some(grouping) = qb.get("grouping_operation") {
        children.push(parse_mysql_wrapper(
            "Group / Aggregate",
            ScanKind::Aggregate,
            grouping,
        ));
    }
    if let Some(dups) = qb.get("duplicates_removal") {
        children.push(parse_mysql_wrapper(
            "Distinct / Dedup",
            ScanKind::Aggregate,
            dups,
        ));
    }
    if let Some(union_res) = qb.get("union_result")
        && let Some(specs) = union_res.get("query_specifications").and_then(Value::as_array)
    {
        let mut union_children = Vec::new();
        for spec in specs {
            if let Some(inner_qb) = spec.get("query_block") {
                union_children.push(parse_mysql_query_block(inner_qb));
            }
        }
        children.push(ExplainNode {
            operation: "UNION".to_string(),
            scan_kind: ScanKind::Other,
            relation: None,
            index_name: None,
            access_type: None,
            estimated_rows: None,
            startup_cost: None,
            total_cost: None,
            filtered_pct: None,
            extra: Vec::new(),
            children: union_children,
        });
    }

    ExplainNode {
        operation: select_id,
        scan_kind: ScanKind::Other,
        relation: None,
        index_name: None,
        access_type: None,
        estimated_rows: None,
        startup_cost: None,
        total_cost: query_cost,
        filtered_pct: None,
        extra,
        children,
    }
}

fn parse_mysql_wrapper(label: &str, kind: ScanKind, val: &Value) -> ExplainNode {
    let mut extra = Vec::new();
    if val
        .get("using_filesort")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        extra.push("Using filesort".to_string());
    }
    if val
        .get("using_temporary_table")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        extra.push("Using temporary".to_string());
    }

    let mut children = Vec::new();
    if let Some(table) = val.get("table") {
        children.push(parse_mysql_table(table));
    }
    if let Some(nested) = val.get("nested_loop").and_then(Value::as_array) {
        for item in nested {
            if let Some(table) = item.get("table") {
                children.push(parse_mysql_table(table));
            }
        }
    }
    if let Some(grouping) = val.get("grouping_operation") {
        children.push(parse_mysql_wrapper(
            "Group / Aggregate",
            ScanKind::Aggregate,
            grouping,
        ));
    }
    if let Some(dups) = val.get("duplicates_removal") {
        children.push(parse_mysql_wrapper(
            "Distinct / Dedup",
            ScanKind::Aggregate,
            dups,
        ));
    }

    ExplainNode {
        operation: label.to_string(),
        scan_kind: kind,
        relation: None,
        index_name: None,
        access_type: None,
        estimated_rows: None,
        startup_cost: None,
        total_cost: val
            .get("cost_info")
            .and_then(|c| c.get("sort_cost"))
            .and_then(json_number_as_f64),
        filtered_pct: None,
        extra,
        children,
    }
}

fn parse_mysql_table(table: &Value) -> ExplainNode {
    let relation = table
        .get("table_name")
        .and_then(Value::as_str)
        .map(str::to_string);

    let access_type = table
        .get("access_type")
        .and_then(Value::as_str)
        .map(str::to_string);

    let scan_kind = match access_type.as_deref() {
        Some("ALL") => ScanKind::FullTableScan,
        Some(
            "const" | "eq_ref" | "ref" | "ref_or_null" | "index_merge" | "unique_subquery"
            | "index_subquery" | "range" | "index" | "fulltext",
        ) => ScanKind::IndexScan,
        _ => ScanKind::Other,
    };

    let operation = match (scan_kind, access_type.as_deref()) {
        (ScanKind::FullTableScan, _) => "Full Table Scan".to_string(),
        (ScanKind::IndexScan, Some(at)) => format!("Index Access ({at})"),
        (_, Some(at)) => format!("Table Access ({at})"),
        _ => "Table Access".to_string(),
    };

    let index_name = table
        .get("key")
        .and_then(Value::as_str)
        .map(str::to_string);

    let estimated_rows = table
        .get("rows_examined_per_scan")
        .or_else(|| table.get("rows"))
        .and_then(json_number_as_f64);

    let filtered_pct = table.get("filtered").and_then(json_number_as_f64);

    let total_cost = table
        .get("cost_info")
        .and_then(|c| {
            c.get("prefix_cost")
                .or_else(|| c.get("eval_cost"))
                .or_else(|| c.get("read_cost"))
        })
        .and_then(json_number_as_f64);

    let mut extra = Vec::new();
    if table
        .get("using_index")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        extra.push("Using index".to_string());
    }
    if table
        .get("using_filesort")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        extra.push("Using filesort".to_string());
    }
    if table
        .get("using_temporary_table")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        extra.push("Using temporary".to_string());
    }
    if let Some(cond) = table.get("attached_condition").and_then(Value::as_str) {
        extra.push(format!("Condition: {cond}"));
    }
    if let Some(pct) = filtered_pct {
        extra.push(format!("Filtered: {pct:.1}%"));
    }

    let mut children = Vec::new();
    if let Some(mat) = table.get("materialized_from_subquery")
        && let Some(inner_qb) = mat.get("query_block")
    {
        children.push(parse_mysql_query_block(inner_qb));
    }

    ExplainNode {
        operation,
        scan_kind,
        relation,
        index_name,
        access_type,
        estimated_rows,
        startup_cost: None,
        total_cost,
        filtered_pct,
        extra,
        children,
    }
}

fn json_number_as_f64(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.parse::<f64>().ok()))
}

fn starts_with_explain_keyword(sql: &str) -> bool {
    let bytes = sql.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    while i < len {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
        } else if bytes[i] == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
        } else if bytes[i] == b'#' {
            i += 1;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
        } else if bytes[i] == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            let mut depth = 1usize;
            while i < len && depth > 0 {
                if bytes[i] == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && i + 1 < len && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
        } else {
            break;
        }
    }
    if i >= len || !(bytes[i].is_ascii_alphabetic() || bytes[i] == b'_') {
        return false;
    }
    let start = i;
    while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
        i += 1;
    }
    sql[start..i].eq_ignore_ascii_case("EXPLAIN")
}
