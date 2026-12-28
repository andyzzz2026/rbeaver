//! Simulated Phase 10 memory & reclamation benchmark:
//! - 2 active connections' MetadataCatalogCache (20 tables x 12 columns each)
//! - 5 SQL result tabs totaling 50,000 rows (5 x 10,000 rows x 8 mixed columns)
//! - Measures build time, estimated columnar+catalog memory, and process Working Set RAM
//!   before load, with 50,000 rows loaded, and after dropping all 5 result tabs.

use std::time::Instant;

use bytes::Bytes;
use compact_str::CompactString;
use rbeaver_core::{
    CellValue, ColumnDefinition, ColumnMeta, ColumnType, MetadataCatalogCache, ResultBatch,
    TableInfo,
};
use uuid::Uuid;

fn process_working_set_mb() -> Option<f64> {
    #[cfg(windows)]
    {
        #[repr(C)]
        struct ProcessMemoryCounters {
            cb: u32,
            page_fault_count: u32,
            peak_working_set_size: usize,
            working_set_size: usize,
            quota_peak_paged_pool_usage: usize,
            quota_paged_pool_usage: usize,
            quota_peak_non_paged_pool_usage: usize,
            quota_non_paged_pool_usage: usize,
            pagefile_usage: usize,
            peak_pagefile_usage: usize,
        }
        unsafe extern "system" {
            fn GetCurrentProcess() -> *mut std::ffi::c_void;
            fn K32GetProcessMemoryInfo(
                process: *mut std::ffi::c_void,
                ppsmem_counters: *mut ProcessMemoryCounters,
                cb: u32,
            ) -> i32;
        }
        let mut counters = ProcessMemoryCounters {
            cb: std::mem::size_of::<ProcessMemoryCounters>() as u32,
            page_fault_count: 0,
            peak_working_set_size: 0,
            working_set_size: 0,
            quota_peak_paged_pool_usage: 0,
            quota_paged_pool_usage: 0,
            quota_peak_non_paged_pool_usage: 0,
            quota_non_paged_pool_usage: 0,
            pagefile_usage: 0,
            peak_pagefile_usage: 0,
        };
        let ok = unsafe {
            K32GetProcessMemoryInfo(
                GetCurrentProcess(),
                &mut counters,
                std::mem::size_of::<ProcessMemoryCounters>() as u32,
            )
        };
        if ok != 0 {
            return Some(counters.working_set_size as f64 / (1024.0 * 1024.0));
        }
    }
    None
}

fn build_batch(rows: usize, tab_idx: usize) -> ResultBatch {
    let cols = vec![
        ColumnMeta::simple("id", ColumnType::Integer, "BIGINT"),
        ColumnMeta::simple("username", ColumnType::Text, "VARCHAR(64)"),
        ColumnMeta::simple("score", ColumnType::Float, "DOUBLE"),
        ColumnMeta::simple("is_active", ColumnType::Boolean, "BOOLEAN"),
        ColumnMeta::simple("created_at", ColumnType::Timestamp, "TIMESTAMPTZ"),
        ColumnMeta::simple("balance", ColumnType::Decimal, "DECIMAL(12,2)"),
        ColumnMeta::simple("note", ColumnType::Text, "TEXT"),
        ColumnMeta::simple("raw_hash", ColumnType::Binary, "BYTEA"),
    ];
    let mut batch = ResultBatch::new(cols, rows);
    for i in 0..rows {
        let id = (tab_idx * rows + i) as i64;
        batch
            .push_row(vec![
                CellValue::Int(id),
                CellValue::Text(CompactString::from(format!("user_{id}"))),
                CellValue::Float((id as f64) * 0.75),
                CellValue::Bool(id % 2 == 0),
                CellValue::Text(CompactString::const_new("2026-12-28T10:30:00Z")),
                CellValue::Text(CompactString::const_new("9876.54")),
                if id % 4 == 0 {
                    CellValue::Null
                } else {
                    CellValue::Text(CompactString::from(format!("note_payload_{id}")))
                },
                if id % 8 == 0 {
                    CellValue::Bytes(Bytes::from_static(&[0xCA, 0xFE, 0xBA, 0xBE, 0x01, 0x02]))
                } else {
                    CellValue::Null
                },
            ])
            .unwrap();
    }
    batch.shrink_to_fit();
    batch
}

fn main() {
    const TABS: usize = 5;
    const ROWS_PER_TAB: usize = 10_000;

    let baseline_ws = process_working_set_mb();

    let t0 = Instant::now();
    let mut catalog = MetadataCatalogCache::default();
    for c in 0..2 {
        let conn_id = Uuid::new_v4();
        let entry = catalog.get_or_create(conn_id);
        let db = format!("app_db_{c}");
        let tables: Vec<TableInfo> = (0..20)
            .map(|t| TableInfo {
                schema: db.clone(),
                name: format!("table_{t}"),
                engine: Some("InnoDB".into()),
                auto_increment: None,
                row_estimate: Some(10_000),
                data_length: None,
                index_length: None,
                collation: None,
                comment: None,
            })
            .collect();
        entry.set_tables(&db, tables);
        for t in 0..20 {
            let cols: Vec<ColumnDefinition> = (0..12)
                .map(|col| ColumnDefinition {
                    name: format!("col_{col}"),
                    ordinal_position: (col + 1) as u32,
                    data_type: "VARCHAR(64)".into(),
                    nullable: col != 0,
                    default_value: None,
                    is_primary_key: col == 0,
                    is_auto_increment: col == 0,
                    extra: None,
                    comment: None,
                })
                .collect();
            entry.set_columns(&db, &format!("table_{t}"), cols);
        }
    }

    let mut tabs: Vec<ResultBatch> = (0..TABS).map(|i| build_batch(ROWS_PER_TAB, i)).collect();
    let build_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let est_catalog_mb = catalog.estimated_memory_bytes() as f64 / (1024.0 * 1024.0);
    let est_tabs_mb: f64 = tabs
        .iter()
        .map(ResultBatch::estimated_memory_bytes)
        .sum::<usize>() as f64
        / (1024.0 * 1024.0);
    let loaded_ws = process_working_set_mb();

    // Prevent compiler optimizing away the allocations before measurement
    let checksum: usize = tabs.iter().map(|b| b.row_count).sum();
    assert_eq!(checksum, TABS * ROWS_PER_TAB);

    tabs.clear();
    tabs.shrink_to_fit();
    drop(tabs);
    let after_drop_ws = process_working_set_mb();

    println!("=== RBeaver Phase 10 Memory Benchmark ===");
    println!("Workload: 2 connections (40 tables x 12 cols cached) + {TABS} tabs x {ROWS_PER_TAB} rows = {checksum} rows");
    println!("Build time:              {build_ms:.2} ms");
    println!("Est. catalog cache RAM:  {est_catalog_mb:.3} MB");
    println!("Est. 50k-row buffer RAM: {est_tabs_mb:.3} MB");
    if let (Some(b), Some(l), Some(a)) = (baseline_ws, loaded_ws, after_drop_ws) {
        println!("Process WS baseline:     {b:.2} MB");
        println!("Process WS (50k loaded): {l:.2} MB");
        println!("Process WS (after drop): {a:.2} MB");
        println!("Delta loaded - baseline: {:+.2} MB", l - b);
        println!("Delta drop - baseline:   {:+.2} MB", a - b);
    }
}
