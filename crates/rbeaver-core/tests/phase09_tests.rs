use compact_str::CompactString;
use rbeaver_core::{
    CellValue, ColumnMeta, ColumnType, CoreError, DangerKind, EngineKind, EnvironmentTag,
    ResultBatch, ScanKind, TransactionMode, TransactionState, build_explain_sql, check_read_only,
    detect_dangerous_statement, detect_dangerous_statements, parse_explain_batch,
    parse_explain_json, requires_safety_confirmation,
};

// -----------------------------------------------------------------------------
// Transaction State Machine Tests
// -----------------------------------------------------------------------------

#[test]
fn auto_mode_ignores_dml_unless_explicit_begin() {
    let mut txn = TransactionState::new_auto();
    assert!(txn.is_auto_commit());
    assert!(!txn.has_uncommitted());

    txn.record_statement("UPDATE users SET active = 1 WHERE id = 1", Some(1));
    assert!(!txn.has_uncommitted());
    assert_eq!(txn.pending_statements, 0);

    // Explicit BEGIN starts a transaction even in auto mode
    txn.record_statement("BEGIN", None);
    assert!(txn.has_uncommitted());
    txn.record_statement("INSERT INTO logs (msg) VALUES ('hi')", Some(1));
    assert_eq!(txn.pending_statements, 1);
    assert_eq!(txn.pending_affected_rows, 1);

    txn.record_statement("COMMIT", None);
    assert!(!txn.has_uncommitted());
    assert_eq!(txn.pending_statements, 0);
    assert_eq!(txn.pending_affected_rows, 0);
}

#[test]
fn manual_mode_tracks_pending_and_resets_on_commit_or_rollback() {
    let mut txn = TransactionState::new_manual();
    assert!(!txn.is_auto_commit());
    assert!(!txn.has_uncommitted());

    // SELECT does not increment pending DML count
    txn.record_statement("SELECT * FROM users", Some(50));
    assert!(!txn.has_uncommitted());
    assert_eq!(txn.pending_statements, 0);

    txn.record_statement("INSERT INTO users (name) VALUES ('a')", Some(1));
    txn.record_statement("UPDATE users SET name = 'b' WHERE id = 1", Some(2));
    assert!(txn.has_uncommitted());
    assert_eq!(txn.pending_statements, 2);
    assert_eq!(txn.pending_affected_rows, 3);

    // ROLLBACK TO SAVEPOINT must NOT clear transaction state
    txn.record_statement("ROLLBACK TO SAVEPOINT rbeaver_grid_persist", None);
    assert!(txn.has_uncommitted());
    assert_eq!(txn.pending_statements, 2);

    // Full ROLLBACK clears everything
    txn.record_statement("ROLLBACK", None);
    assert!(!txn.has_uncommitted());
    assert_eq!(txn.pending_statements, 0);
    assert_eq!(txn.pending_affected_rows, 0);

    // Grid persist increments count in manual mode
    txn.record_grid_persist(4, 7);
    assert!(txn.has_uncommitted());
    assert_eq!(txn.pending_statements, 4);
    assert_eq!(txn.pending_affected_rows, 7);

    txn.on_commit();
    assert!(!txn.has_uncommitted());
    assert_eq!(txn.pending_statements, 0);

    // Switching back to Auto clears pending state
    txn.record_grid_persist(1, 1);
    assert!(txn.has_uncommitted());
    txn.on_mode_changed(TransactionMode::Auto);
    assert!(txn.is_auto_commit());
    assert!(!txn.has_uncommitted());
    assert_eq!(txn.pending_statements, 0);
}

#[test]
fn manual_mode_handles_leading_comments_and_start_transaction() {
    let mut txn = TransactionState::new_auto();
    txn.record_statement("/* open tx */\nSTART TRANSACTION", None);
    assert!(txn.has_uncommitted());
    txn.record_statement("-- delete\nDELETE FROM temp_rows WHERE id = 5", Some(2));
    assert_eq!(txn.pending_statements, 1);
    assert_eq!(txn.pending_affected_rows, 2);
    txn.on_rollback();
    assert!(!txn.has_uncommitted());
}

// -----------------------------------------------------------------------------
// Dangerous-Query Detector & Read-Only Guard Tests
// -----------------------------------------------------------------------------

#[test]
fn detects_delete_and_update_without_top_level_where() {
    let del = detect_dangerous_statement("DELETE FROM users;").expect("should flag DELETE");
    assert_eq!(del.kind, DangerKind::DeleteWithoutWhere);
    assert_eq!(del.kind.short_label(), "DELETE without WHERE");

    assert!(detect_dangerous_statement("DELETE FROM users WHERE id = 1;").is_none());

    // Nested WHERE inside a subquery must NOT bypass the top-level check
    let nested = detect_dangerous_statement("DELETE FROM (SELECT * FROM users WHERE a = 1);")
        .expect("should flag DELETE with only nested WHERE");
    assert_eq!(nested.kind, DangerKind::DeleteWithoutWhere);

    // String literal containing WHERE must NOT bypass the check
    let literal = detect_dangerous_statement("UPDATE users SET note = 'WHERE id = 1';")
        .expect("should flag UPDATE with WHERE inside literal");
    assert_eq!(literal.kind, DangerKind::UpdateWithoutWhere);

    assert!(detect_dangerous_statement("UPDATE users SET active = 0 WHERE id = 5;").is_none());
}

#[test]
fn detects_drop_truncate_cte_and_commented_statements() {
    let drop_tbl = detect_dangerous_statement("DROP TABLE users;").expect("DROP TABLE");
    assert_eq!(
        drop_tbl.kind,
        DangerKind::DropStatement {
            object_kind: Some("TABLE".to_string())
        }
    );

    let drop_db = detect_dangerous_statement("DROP DATABASE app;").expect("DROP DATABASE");
    assert_eq!(
        drop_db.kind,
        DangerKind::DropStatement {
            object_kind: Some("DATABASE".to_string())
        }
    );

    let trunc = detect_dangerous_statement("TRUNCATE TABLE logs;").expect("TRUNCATE");
    assert_eq!(trunc.kind, DangerKind::TruncateStatement);

    let cte = detect_dangerous_statement("WITH cte AS (SELECT 1) DELETE FROM users;")
        .expect("CTE DELETE without WHERE");
    assert_eq!(cte.kind, DangerKind::DeleteWithoutWhere);

    let commented = detect_dangerous_statement("-- dangerous\nDELETE FROM users")
        .expect("commented DELETE");
    assert_eq!(commented.kind, DangerKind::DeleteWithoutWhere);

    assert!(detect_dangerous_statement("SELECT * FROM users").is_none());
    assert!(detect_dangerous_statement("INSERT INTO users (id) VALUES (1)").is_none());
    assert!(detect_dangerous_statement("EXPLAIN SELECT * FROM users").is_none());
}

#[test]
fn safety_confirmation_skips_local_and_flags_non_local() {
    let sql = "DELETE FROM users;";
    assert!(requires_safety_confirmation(sql, EnvironmentTag::Local).is_none());
    assert!(requires_safety_confirmation(sql, EnvironmentTag::Dev).is_some());
    assert!(requires_safety_confirmation(sql, EnvironmentTag::Staging).is_some());
    assert!(requires_safety_confirmation(sql, EnvironmentTag::Production).is_some());

    let flagged = detect_dangerous_statements(
        &["SELECT 1", "DELETE FROM users;", "DROP TABLE tmp"],
        EnvironmentTag::Production,
    );
    assert_eq!(flagged.len(), 2);
}

#[test]
fn read_only_guard_allows_safe_explain_and_blocks_mutating_explain_analyze() {
    assert!(matches!(
        check_read_only("DELETE FROM users;", true),
        Err(CoreError::ReadOnlyViolation(_))
    ));
    assert!(check_read_only("EXPLAIN FORMAT=JSON SELECT * FROM users", true).is_ok());
    assert!(check_read_only("EXPLAIN (ANALYZE false, FORMAT JSON) SELECT * FROM users", true).is_ok());
    assert!(matches!(
        check_read_only("EXPLAIN ANALYZE DELETE FROM users WHERE id = 1", true),
        Err(CoreError::ReadOnlyViolation(_))
    ));
    assert!(matches!(
        check_read_only("EXPLAIN (ANALYZE true, FORMAT JSON) UPDATE users SET a = 1", true),
        Err(CoreError::ReadOnlyViolation(_))
    ));
}

// -----------------------------------------------------------------------------
// Explain Plan Builder & Parser Tests
// -----------------------------------------------------------------------------

#[test]
fn build_explain_sql_matches_engine_dialect() {
    let sql = "  SELECT * FROM users;  ";
    assert_eq!(
        build_explain_sql(sql, EngineKind::MySql),
        "EXPLAIN FORMAT=JSON SELECT * FROM users"
    );
    assert_eq!(
        build_explain_sql(sql, EngineKind::MariaDb),
        "EXPLAIN FORMAT=JSON SELECT * FROM users"
    );
    assert_eq!(
        build_explain_sql(sql, EngineKind::PostgreSql),
        "EXPLAIN (ANALYZE false, FORMAT JSON) SELECT * FROM users"
    );
    assert_eq!(
        build_explain_sql("EXPLAIN SELECT * FROM users;", EngineKind::PostgreSql),
        "EXPLAIN SELECT * FROM users"
    );
}

#[test]
fn parses_postgresql_explain_json_tree() {
    let pg_json = r#"[
      {
        "Plan": {
          "Node Type": "Nested Loop",
          "Join Type": "Inner",
          "Startup Cost": 0.43,
          "Total Cost": 42.50,
          "Plan Rows": 10,
          "Plans": [
            {
              "Node Type": "Seq Scan",
              "Relation Name": "orders",
              "Alias": "o",
              "Startup Cost": 0.00,
              "Total Cost": 20.00,
              "Plan Rows": 100,
              "Filter": "(o.status = 'paid'::text)"
            },
            {
              "Node Type": "Index Scan",
              "Scan Direction": "Forward",
              "Index Name": "users_pkey",
              "Relation Name": "users",
              "Alias": "u",
              "Startup Cost": 0.43,
              "Total Cost": 2.25,
              "Plan Rows": 1,
              "Index Cond": "(u.id = o.user_id)"
            }
          ]
        },
        "Planning Time": 0.35
      }
    ]"#;

    let plan = parse_explain_json(
        EngineKind::PostgreSql,
        "SELECT * FROM orders o JOIN users u ON u.id = o.user_id",
        "EXPLAIN (ANALYZE false, FORMAT JSON) SELECT * FROM orders o JOIN users u ON u.id = o.user_id",
        pg_json,
    );

    assert_eq!(plan.node_count(), 3);
    assert!(plan.has_full_table_scan);
    assert_eq!(plan.planning_time_ms, Some(0.35));
    assert_eq!(plan.total_cost, Some(42.5));

    let rows = plan.flatten();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].depth, 0);
    assert_eq!(rows[0].node.scan_kind, ScanKind::Join);
    assert_eq!(rows[1].depth, 1);
    assert_eq!(rows[1].node.scan_kind, ScanKind::FullTableScan);
    assert_eq!(rows[1].node.relation.as_deref(), Some("orders (o)"));
    assert_eq!(rows[1].node.estimated_rows, Some(100.0));
    assert!(rows[1].node.extra.iter().any(|e| e.contains("Filter:")));
    assert_eq!(rows[2].depth, 1);
    assert_eq!(rows[2].node.scan_kind, ScanKind::IndexScan);
    assert_eq!(rows[2].node.index_name.as_deref(), Some("users_pkey"));
}

#[test]
fn parses_mysql_explain_json_tree_and_batch() {
    let mysql_json = r#"{
      "query_block": {
        "select_id": 1,
        "cost_info": {
          "query_cost": "18.45"
        },
        "ordering_operation": {
          "using_filesort": true,
          "nested_loop": [
            {
              "table": {
                "table_name": "users",
                "access_type": "ALL",
                "rows_examined_per_scan": 120,
                "filtered": "100.00",
                "cost_info": {
                  "read_cost": "12.00"
                }
              }
            },
            {
              "table": {
                "table_name": "orders",
                "access_type": "ref",
                "key": "idx_orders_user_id",
                "rows_examined_per_scan": 3,
                "filtered": "100.00",
                "using_index": true,
                "attached_condition": "(orders.status = 'open')"
              }
            }
          ]
        }
      }
    }"#;

    let mut batch = ResultBatch::new(
        vec![ColumnMeta::simple(
            CompactString::from("EXPLAIN"),
            ColumnType::Json,
            CompactString::from("json"),
        )],
        1,
    );
    batch
        .push_row(vec![CellValue::Text(CompactString::from(mysql_json))])
        .unwrap();

    let plan = parse_explain_batch(
        EngineKind::MySql,
        "SELECT * FROM users JOIN orders ON orders.user_id = users.id ORDER BY users.id",
        "EXPLAIN FORMAT=JSON SELECT * FROM users JOIN orders ON orders.user_id = users.id ORDER BY users.id",
        &batch,
    );

    assert_eq!(plan.node_count(), 4);
    assert!(plan.has_full_table_scan);
    assert_eq!(plan.total_cost, Some(18.45));

    let rows = plan.flatten();
    assert_eq!(rows[0].node.operation, "Query Block #1");
    assert_eq!(rows[1].node.scan_kind, ScanKind::Sort);
    assert!(rows[1].node.extra.iter().any(|e| e == "Using filesort"));
    assert_eq!(rows[2].node.scan_kind, ScanKind::FullTableScan);
    assert_eq!(rows[2].node.relation.as_deref(), Some("users"));
    assert_eq!(rows[3].node.scan_kind, ScanKind::IndexScan);
    assert_eq!(rows[3].node.index_name.as_deref(), Some("idx_orders_user_id"));
    assert!(rows[3].node.extra.iter().any(|e| e == "Using index"));
}
