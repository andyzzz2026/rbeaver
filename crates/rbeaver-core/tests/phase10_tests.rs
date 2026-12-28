use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use compact_str::CompactString;
use rbeaver_core::{
    CatalogLruLimits, CellValue, ColumnDefinition, ColumnMeta, ColumnType, ConnectionConfig,
    ConnectionSecrets, CoreResult, DatabaseDriver, DatabaseInfo, DriverRegistry, EngineKind,
    ExternalDriverAdapter, ExternalDriverTransport, MetadataCatalogCache, QueryRequest,
    ResultBatch, RpcBatchPayload, TableInfo, eq_normalized_ident, format_cell_for_grid,
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

fn sample_columns() -> Vec<ColumnMeta> {
    vec![
        ColumnMeta::simple("id", ColumnType::Integer, "BIGINT"),
        ColumnMeta::simple("name", ColumnType::Text, "VARCHAR(64)"),
        ColumnMeta::simple("score", ColumnType::Float, "DOUBLE"),
        ColumnMeta::simple("active", ColumnType::Boolean, "BOOLEAN"),
        ColumnMeta::simple("created_at", ColumnType::Timestamp, "TIMESTAMPTZ"),
        ColumnMeta::simple("amount", ColumnType::Decimal, "DECIMAL(12,2)"),
        ColumnMeta::simple("note", ColumnType::Text, "TEXT"),
        ColumnMeta::simple("payload", ColumnType::Binary, "BYTEA"),
    ]
}

#[test]
fn column_buffer_shrink_and_zero_clone_formatting() {
    let cols = vec![
        ColumnMeta::simple("id", ColumnType::Integer, "INT"),
        ColumnMeta::simple("label", ColumnType::Text, "TEXT"),
        ColumnMeta::simple("raw", ColumnType::Binary, "BYTEA"),
    ];
    let mut batch = ResultBatch::new(cols, 1024);
    batch
        .push_row(vec![
            CellValue::Int(12_345),
            CellValue::Text(CompactString::const_new("alpha\nbeta")),
            CellValue::Bytes(Bytes::from_static(&[0xDE, 0xAD, 0xBE, 0xEF])),
        ])
        .unwrap();
    batch
        .push_row(vec![CellValue::Null, CellValue::Null, CellValue::Null])
        .unwrap();

    let before = batch.estimated_memory_bytes();
    batch.shrink_to_fit();
    let after = batch.estimated_memory_bytes();
    assert!(after < before, "expected shrink_to_fit to reduce memory: {before} -> {after}");

    assert_eq!(batch.buffers[1].get_text_ref(0), Some("alpha\nbeta"));
    assert_eq!(batch.buffers[1].get_text_ref(1), None);
    assert_eq!(batch.format_cell(0, 0).as_deref(), Some("12345"));
    assert_eq!(batch.format_cell(1, 0).as_deref(), Some("NULL"));
    assert_eq!(format_cell_for_grid(&batch, 0, 0, true), "12,345");
    assert_eq!(format_cell_for_grid(&batch, 0, 1, false), "alpha ↵ beta");
    assert_eq!(format_cell_for_grid(&batch, 0, 2, false), "0xDEADBEEF");
    assert_eq!(format_cell_for_grid(&batch, 1, 1, true), "[NULL]");
}

#[test]
fn fifty_thousand_row_columnar_memory_footprint() {
    const ROWS: usize = 50_000;
    let mut batch = ResultBatch::new(sample_columns(), ROWS);
    for i in 0..ROWS {
        let note = if i % 3 == 0 {
            CellValue::Null
        } else {
            CellValue::Text(CompactString::from(format!("row-note-{i}")))
        };
        let payload = if i % 10 == 0 {
            CellValue::Bytes(Bytes::from_static(&[1, 2, 3, 4, 5, 6, 7, 8]))
        } else {
            CellValue::Null
        };
        batch
            .push_row(vec![
                CellValue::Int(i as i64),
                CellValue::Text(CompactString::from(format!("user_{i}"))),
                CellValue::Float((i as f64) * 1.25),
                CellValue::Bool(i % 2 == 0),
                CellValue::Text(CompactString::const_new("2026-12-28T10:00:00Z")),
                CellValue::Text(CompactString::const_new("1234.56")),
                note,
                payload,
            ])
            .unwrap();
    }
    batch.shrink_to_fit();

    let mb = batch.estimated_memory_bytes() as f64 / (1024.0 * 1024.0);
    assert!(
        mb < 25.0,
        "expected 50k x 8 columnar batch to stay under 25 MB, got {mb:.2} MB"
    );
    assert_eq!(batch.row_count, ROWS);
    assert_eq!(format_cell_for_grid(&batch, 49_999, 0, true), "49,999");
    assert_eq!(batch.buffers[1].get_text_ref(42), Some("user_42"));
}

#[test]
fn catalog_cache_lru_and_memory_estimate() {
    assert!(eq_normalized_ident("`Users`", "users"));
    assert!(eq_normalized_ident("\"PUBLIC\"", " public "));
    assert!(!eq_normalized_ident("orders", "order_items"));

    let mut cache = MetadataCatalogCache::new(CatalogLruLimits {
        max_databases_cached: 2,
        max_tables_cached: 2,
        max_routines_per_database: 10,
    });
    let conn = Uuid::new_v4();
    let cat = cache.get_or_create(conn);
    cat.set_databases(vec![DatabaseInfo {
        name: "AppDB".into(),
        charset: None,
        collation: None,
        owner: None,
        size_bytes: None,
    }]);
    assert_eq!(cat.resolve_database_name("`appdb`"), Some("AppDB"));

    cat.set_tables(
        "db1",
        vec![TableInfo {
            schema: "db1".into(),
            name: "t1".into(),
            engine: None,
            auto_increment: None,
            row_estimate: Some(10),
            data_length: None,
            index_length: None,
            collation: None,
            comment: None,
        }],
    );
    cat.set_tables(
        "db2",
        vec![TableInfo {
            schema: "db2".into(),
            name: "t2".into(),
            engine: None,
            auto_increment: None,
            row_estimate: Some(20),
            data_length: None,
            index_length: None,
            collation: None,
            comment: None,
        }],
    );
    // Touch db1 so db2 becomes least-recently-used.
    assert!(cat.touch_tables("db1").is_some());
    cat.set_tables(
        "db3",
        vec![TableInfo {
            schema: "db3".into(),
            name: "t3".into(),
            engine: None,
            auto_increment: None,
            row_estimate: Some(30),
            data_length: None,
            index_length: None,
            collation: None,
            comment: None,
        }],
    );
    assert!(cat.has_tables("db1"));
    assert!(!cat.has_tables("db2"));
    assert!(cat.has_tables("db3"));

    cat.set_columns(
        "db1",
        "t1",
        vec![ColumnDefinition {
            name: "id".into(),
            ordinal_position: 1,
            data_type: "BIGINT".into(),
            nullable: false,
            default_value: None,
            is_primary_key: true,
            is_auto_increment: true,
            extra: None,
            comment: None,
        }],
    );
    assert!(cache.estimated_memory_bytes() > 0);
}

#[test]
fn driver_registry_parses_example_manifest() {
    let manifest_json = include_str!("../../../docs/drivers.example.json");
    let registry = DriverRegistry::from_json_str(manifest_json).unwrap();
    registry.validate().unwrap();
    assert_eq!(registry.schema_version(), 1);
    assert_eq!(registry.drivers().len(), 4);

    for engine_id in ["mssql", "oracle", "clickhouse", "duckdb"] {
        assert!(
            registry.find_by_engine_id(engine_id).is_some(),
            "missing example manifest entry for {engine_id}"
        );
    }

    let resolved = registry
        .resolve_executable_path("rbeaver-driver-duckdb", std::path::Path::new("drivers"))
        .unwrap();
    assert!(
        resolved
            .to_string_lossy()
            .ends_with("rbeaver-driver-duckdb.exe")
    );
}

#[test]
fn rpc_batch_payload_round_trip() {
    let cols = vec![
        ColumnMeta::simple("b", ColumnType::Boolean, "BOOL"),
        ColumnMeta::simple("i", ColumnType::Integer, "INT"),
        ColumnMeta::simple("f", ColumnType::Float, "FLOAT"),
        ColumnMeta::simple("t", ColumnType::Text, "TEXT"),
        ColumnMeta::simple("bin", ColumnType::Binary, "BYTEA"),
    ];
    let mut batch = ResultBatch::new(cols, 3);
    batch
        .push_row(vec![
            CellValue::Bool(true),
            CellValue::Int(-42),
            CellValue::Float(3.5),
            CellValue::Text(CompactString::const_new("hello")),
            CellValue::Bytes(Bytes::from_static(&[0x00, 0x01, 0xFE, 0xFF])),
        ])
        .unwrap();
    batch
        .push_row(vec![
            CellValue::Null,
            CellValue::Null,
            CellValue::Null,
            CellValue::Null,
            CellValue::Null,
        ])
        .unwrap();
    batch.execution_time_ms = 15;
    batch.fetch_time_ms = 2;
    batch.has_more = true;

    let payload = RpcBatchPayload::from_result_batch(&batch);
    let encoded = serde_json::to_string(&payload).unwrap();
    let decoded_payload: RpcBatchPayload = serde_json::from_str(&encoded).unwrap();
    let restored = decoded_payload.into_result_batch().unwrap();

    assert_eq!(restored, batch);
}

struct MockTransport {
    calls: Arc<Mutex<Vec<String>>>,
    notifications: Arc<Mutex<Vec<String>>>,
    stall_query: bool,
}

#[async_trait]
impl ExternalDriverTransport for MockTransport {
    async fn call(&self, method: &str, _params: Value) -> CoreResult<Value> {
        self.calls.lock().unwrap().push(method.to_string());
        match method {
            "driver.test_connection" => Ok(json!({ "server_version": "DuckDB 1.2.0" })),
            "session.connect" => Ok(json!({
                "session_id": "sess-1",
                "server_version": "DuckDB 1.2.0"
            })),
            "session.ping" | "session.close" | "tx.commit" | "tx.rollback" => Ok(json!({})),
            "metadata.list_databases" => Ok(json!([{
                "name": "main",
                "charset": null,
                "collation": null,
                "owner": null,
                "size_bytes": null
            }])),
            "metadata.list_tables" => Ok(json!([{
                "schema": "main",
                "name": "events",
                "engine": "duckdb",
                "auto_increment": null,
                "row_estimate": 100,
                "data_length": null,
                "index_length": null,
                "collation": null,
                "comment": null
            }])),
            "query.execute" => {
                if self.stall_query {
                    tokio::time::sleep(Duration::from_secs(10)).await;
                }
                let mut batch = ResultBatch::new(
                    vec![ColumnMeta::simple("val", ColumnType::Integer, "INTEGER")],
                    1,
                );
                batch.push_row(vec![CellValue::Int(77)]).unwrap();
                Ok(serde_json::to_value(RpcBatchPayload::from_result_batch(&batch)).unwrap())
            }
            other => panic!("unexpected mock method: {other}"),
        }
    }

    async fn notify(&self, method: &str, _params: Value) -> CoreResult<()> {
        self.notifications.lock().unwrap().push(method.to_string());
        Ok(())
    }

    async fn shutdown(&self) -> CoreResult<()> {
        self.calls.lock().unwrap().push("shutdown".to_string());
        Ok(())
    }
}

#[tokio::test]
async fn external_driver_adapter_end_to_end_with_mock_transport() {
    let registry = DriverRegistry::from_json_str(include_str!("../../../docs/drivers.example.json"))
        .unwrap();
    let manifest = registry.find_by_id("rbeaver-driver-duckdb").unwrap().clone();

    let calls = Arc::new(Mutex::new(Vec::new()));
    let notifications = Arc::new(Mutex::new(Vec::new()));
    let calls_c = calls.clone();
    let notifs_c = notifications.clone();

    let adapter = ExternalDriverAdapter::with_transport_factory(
        manifest.clone(),
        Arc::new(move |_| {
            Ok(Arc::new(MockTransport {
                calls: calls_c.clone(),
                notifications: notifs_c.clone(),
                stall_query: false,
            }))
        }),
    );

    let cfg = ConnectionConfig::new("Local DuckDB", EngineKind::PostgreSql, "localhost", "user");
    let secrets = ConnectionSecrets::default();

    assert_eq!(
        adapter.test_connection(&cfg, &secrets).await.unwrap(),
        "DuckDB 1.2.0"
    );

    let session = adapter.connect(&cfg, &secrets).await.unwrap();
    assert_eq!(session.server_version(), "DuckDB 1.2.0");
    assert_eq!(session.list_databases().await.unwrap()[0].name, "main");
    assert_eq!(session.list_tables("main").await.unwrap()[0].name, "events");

    let batch = session
        .execute_query(QueryRequest::new("SELECT 77 AS val"), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(batch.get_cell(0, 0), Some(CellValue::Int(77)));

    session.commit().await.unwrap();
    session.rollback().await.unwrap();
    session.ping().await.unwrap();
    session.close().await.unwrap();

    // Verify cancellation sends `query.cancel` notification
    let cancel_notifs = Arc::new(Mutex::new(Vec::new()));
    let cn = cancel_notifs.clone();
    let cancel_adapter = ExternalDriverAdapter::with_transport_factory(
        manifest,
        Arc::new(move |_| {
            Ok(Arc::new(MockTransport {
                calls: Arc::new(Mutex::new(Vec::new())),
                notifications: cn.clone(),
                stall_query: true,
            }))
        }),
    );
    let cancel_session = cancel_adapter.connect(&cfg, &secrets).await.unwrap();
    let token = CancellationToken::new();
    let token_clone = token.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(25)).await;
        token_clone.cancel();
    });
    let err = cancel_session
        .execute_query(QueryRequest::new("SELECT pg_sleep(10)"), token)
        .await
        .unwrap_err();
    assert!(matches!(err, rbeaver_core::CoreError::Cancelled));
    assert_eq!(cancel_notifs.lock().unwrap().as_slice(), ["query.cancel"]);
}
