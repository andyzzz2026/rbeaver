use bytes::Bytes;
use compact_str::CompactString;
use rbeaver_core::*;

#[test]
fn default_fetch_limit_is_200() {
    assert_eq!(DEFAULT_FETCH_LIMIT, 200);
    let req = QueryRequest::new("SELECT 1");
    assert_eq!(req.fetch_limit, 200);
    assert_eq!(req.offset, None);
}

#[test]
fn connection_config_roundtrip_and_secret_redaction() {
    let mut cfg = ConnectionConfig::new("Prod Read Replica", EngineKind::PostgreSql, "db.internal", "readonly");
    cfg.default_database = Some("analytics".into());
    cfg.read_only = true;
    cfg.env_tag = EnvironmentTag::Production;
    cfg.tls_mode = TlsMode::VerifyFull;
    cfg.ssh_tunnel = Some(SshTunnelConfig::with_private_key(
        "bastion.internal",
        "ops",
        "~/.ssh/id_ed25519",
        true,
    ));

    let json = serde_json::to_string(&cfg).expect("serialize ConnectionConfig");
    assert!(!json.contains("password"));
    assert!(!json.contains("passphrase_value"));
    let restored: ConnectionConfig = serde_json::from_str(&json).expect("deserialize ConnectionConfig");
    assert_eq!(cfg, restored);
    assert_eq!(cfg.port, 5432);
    assert!(cfg.env_tag.is_production());

    let secrets = ConnectionSecrets {
        db_password: Some("super-secret-db-pass".into()),
        ssh_password: Some("super-secret-ssh-pass".into()),
        ssh_key_passphrase: Some("super-secret-key-phrase".into()),
    };
    let debug_str = format!("{secrets:?}");
    assert!(!debug_str.contains("super-secret"));
    assert!(debug_str.contains("[REDACTED]"));
}

#[test]
fn engine_identifier_quoting() {
    assert_eq!(EngineKind::MySql.quote_ident("user`name"), "`user``name`");
    assert_eq!(EngineKind::MariaDb.quote_qualified(Some("app"), "orders"), "`app`.`orders`");
    assert_eq!(EngineKind::PostgreSql.quote_ident("user\"name"), "\"user\"\"name\"");
    assert_eq!(
        EngineKind::PostgreSql.quote_qualified(Some("public"), "users"),
        "\"public\".\"users\""
    );
}

#[test]
fn column_buffer_formatting_nulls_utf8_and_memory() {
    let cols = vec![
        ColumnMeta::simple("id", ColumnType::Integer, "BIGINT"),
        ColumnMeta::simple("active", ColumnType::Boolean, "BOOLEAN"),
        ColumnMeta::simple("score", ColumnType::Float, "DOUBLE"),
        ColumnMeta::simple("name", ColumnType::Text, "VARCHAR(255)"),
        ColumnMeta::simple("payload", ColumnType::Binary, "BLOB"),
    ];

    let mut batch = ResultBatch::new(cols, 4);
    batch
        .push_row(vec![
            CellValue::Int(1),
            CellValue::Bool(true),
            CellValue::Float(98.5),
            CellValue::Text(CompactString::from("Nguyễn Văn A — 🚀")),
            CellValue::Bytes(Bytes::from_static(&[0xDE, 0xAD, 0xBE, 0xEF])),
        ])
        .unwrap();

    // Row with NULLs and a large binary payload (>64 bytes)
    batch
        .push_row(vec![
            CellValue::Null,
            CellValue::Null,
            CellValue::Null,
            CellValue::Null,
            CellValue::Bytes(Bytes::from(vec![0xABu8; 80])),
        ])
        .unwrap();

    assert_eq!(batch.row_count, 2);
    assert_eq!(batch.format_cell(0, 0).as_deref(), Some("1"));
    assert_eq!(batch.format_cell(0, 1).as_deref(), Some("true"));
    assert_eq!(batch.format_cell(0, 2).as_deref(), Some("98.5"));
    assert_eq!(batch.format_cell(0, 3).as_deref(), Some("Nguyễn Văn A — 🚀"));
    assert_eq!(batch.format_cell(0, 4).as_deref(), Some("0xDEADBEEF"));
    assert!(!batch.is_null(0, 3));

    assert!(batch.is_null(1, 0));
    assert!(batch.is_null(1, 3));
    assert_eq!(batch.format_cell(1, 0).as_deref(), Some("NULL"));
    assert_eq!(batch.get_cell(1, 3), Some(CellValue::Null));

    let blob_preview = batch.format_cell(1, 4).unwrap();
    assert!(blob_preview.starts_with("0xABAB"));
    assert!(blob_preview.ends_with("… (80 bytes)"));

    assert_eq!(batch.get_cell(99, 0), None);
    assert!(batch.estimated_memory_bytes() > 0);

    // SQL literal formatting
    assert_eq!(
        CellValue::Text("O'Reilly".into()).to_sql_literal(EngineKind::PostgreSql),
        "'O''Reilly'"
    );
    assert_eq!(
        CellValue::Bytes(Bytes::from_static(&[0x0A, 0xFF])).to_sql_literal(EngineKind::MySql),
        "X'0AFF'"
    );
    assert_eq!(
        CellValue::Bytes(Bytes::from_static(&[0x0A, 0xFF])).to_sql_literal(EngineKind::PostgreSql),
        "'\\x0AFF'"
    );
}

#[test]
fn column_buffer_rejects_mismatched_types() {
    let mut int_buf = ColumnBuffer::new_for_type(ColumnType::Integer, 2);
    assert!(int_buf.push_cell(CellValue::Int(42)).is_ok());
    assert!(int_buf.push_cell(CellValue::Text("oops".into())).is_err());

    // Text buffer accepts any value via display string
    let mut text_buf = ColumnBuffer::new_for_type(ColumnType::Text, 2);
    assert!(text_buf.push_cell(CellValue::Int(42)).is_ok());
    assert_eq!(text_buf.format_cell(0).as_deref(), Some("42"));
}

#[test]
fn sql_splitter_handles_quotes_comments_and_dollar_quotes() {
    let script = r#"
        -- Leading comment with semicolon ;
        SELECT 'hello; world', 'it''s ; fine', "col;name", `tick;col` FROM t1;

        /* Block comment with ;
           /* Nested block comment ; */
           still comment ; */
        CREATE FUNCTION f() RETURNS void AS $fn$
        BEGIN
            PERFORM 1;
            PERFORM 'a;b';
        END;
        $fn$ LANGUAGE plpgsql;

        # MySQL hash comment ;
        SELECT 42
    "#;

    let stmts = split_statements(script);
    assert_eq!(stmts.len(), 3);
    assert!(stmts[0].sql.contains("SELECT 'hello; world'"));
    assert!(stmts[1].sql.contains("CREATE FUNCTION f()"));
    assert!(stmts[1].sql.contains("PERFORM 1;"));
    assert!(stmts[2].sql.ends_with("SELECT 42"));

    // Verify spans match original slices exactly
    for s in &stmts {
        assert_eq!(&script[s.start_byte..s.end_byte], s.sql.as_str());
    }
}

#[test]
fn sql_splitter_ignores_empty_and_comment_only_segments() {
    let script = ";;; -- just a comment ;\n /* only block */ ; SELECT 1; ; ";
    let stmts = split_statements(script);
    assert_eq!(stmts.len(), 1);
    assert_eq!(stmts[0].sql, "SELECT 1");
}

#[test]
fn statement_at_cursor_picks_expected_statement() {
    let script = "SELECT 1;\nSELECT 2;\nSELECT 3;";
    let stmts = split_statements(script);
    assert_eq!(stmts.len(), 3);

    // Cursor inside statement 1
    assert_eq!(statement_at_cursor(script, 3).unwrap().sql, "SELECT 1");
    // Cursor right on semicolon after statement 1
    assert_eq!(statement_at_cursor(script, 8).unwrap().sql, "SELECT 1");
    // Cursor inside statement 2
    let s2_mid = stmts[1].start_byte + 2;
    assert_eq!(statement_at_cursor(script, s2_mid).unwrap().sql, "SELECT 2");
    // Cursor at very end of buffer
    assert_eq!(
        statement_at_cursor(script, script.len()).unwrap().sql,
        "SELECT 3"
    );
}

#[test]
fn read_only_guard_blocks_mutations_and_allows_reads() {
    let read_queries = [
        "SELECT * FROM users",
        "  -- comment\n  SELECT id FROM orders",
        "/* header */ SHOW TABLES",
        "EXPLAIN SELECT * FROM users",
        "WITH active AS (SELECT * FROM users WHERE active = 1) SELECT * FROM active",
    ];
    for q in read_queries {
        assert!(!is_mutating_statement(q), "expected read-only: {q}");
        assert!(check_read_only(q, true).is_ok());
    }

    let mutating_queries = [
        "INSERT INTO users VALUES (1)",
        "  /* comment */ UPDATE users SET active = 0",
        "-- danger\nDELETE FROM users WHERE id = 1",
        "REPLACE INTO users VALUES (1)",
        "DROP TABLE users",
        "ALTER TABLE users ADD COLUMN age INT",
        "TRUNCATE TABLE logs",
        "CREATE TABLE foo (id INT)",
        "GRANT ALL ON db.* TO 'u'",
        "REVOKE SELECT ON db.* FROM 'u'",
        "WITH doomed AS (SELECT id FROM users) DELETE FROM users WHERE id IN (SELECT id FROM doomed)",
        "WITH upd AS (SELECT 1 AS id) UPDATE users SET active = 0",
    ];
    for q in mutating_queries {
        assert!(is_mutating_statement(q), "expected mutating: {q}");
        assert!(matches!(
            check_read_only(q, true),
            Err(CoreError::ReadOnlyViolation(_))
        ));
        assert!(check_read_only(q, false).is_ok());
    }
}

#[test]
fn query_rewriter_applies_filter_and_sort_per_dialect() {
    let base = "SELECT id, name FROM users;";
    assert_eq!(
        rewrite_query_with_filter_and_sort(base, EngineKind::MySql, None, None),
        "SELECT id, name FROM users"
    );

    let sort = SortClause::new("created_at", SortDirection::Desc);
    let mysql_sql = rewrite_query_with_filter_and_sort(
        base,
        EngineKind::MySql,
        Some("id > 10 AND name LIKE 'A%'"),
        Some(&sort),
    );
    assert_eq!(
        mysql_sql,
        "SELECT * FROM (SELECT id, name FROM users) AS _rbeaver_sub WHERE (id > 10 AND name LIKE 'A%') ORDER BY `created_at` DESC"
    );

    let pg_sql = rewrite_query_with_filter_and_sort(
        base,
        EngineKind::PostgreSql,
        None,
        Some(&SortClause::new("id", SortDirection::Asc)),
    );
    assert_eq!(
        pg_sql,
        "SELECT * FROM (SELECT id, name FROM users) AS _rbeaver_sub ORDER BY \"id\" ASC"
    );
}

#[test]
fn ddl_generator_produces_mysql_and_postgres_statements() {
    let col = ColumnDefinition {
        name: "email".into(),
        data_type: "VARCHAR(255)".into(),
        nullable: false,
        default_value: None,
        is_primary_key: false,
        is_auto_increment: false,
        extra: None,
        comment: Some("User's email".into()),
        ordinal_position: 2,
    };
    let idx = IndexInfo {
        name: "idx_users_email".into(),
        table_name: "users".into(),
        columns: vec!["email".into()],
        is_unique: true,
        is_primary: false,
        index_type: Some("btree".into()),
        comment: None,
    };

    let ops = vec![
        SchemaDiffOp::AddColumn {
            column: col.clone(),
            after: Some("id".into()),
        },
        SchemaDiffOp::AddIndex { index: idx },
        SchemaDiffOp::DropColumn {
            column_name: "legacy".into(),
        },
    ];

    let mysql_ddl = generate_ddl_for_engine(EngineKind::MySql, Some("app"), "users", &ops).unwrap();
    assert_eq!(mysql_ddl.len(), 3);
    assert!(mysql_ddl[0].contains("ALTER TABLE `app`.`users` ADD COLUMN `email` VARCHAR(255) NOT NULL COMMENT 'User''s email' AFTER `id`;"));
    assert!(mysql_ddl[1].contains("ADD UNIQUE INDEX `idx_users_email` (`email`);"));
    assert!(mysql_ddl[2].contains("DROP COLUMN `legacy`;"));

    let pg_ddl =
        generate_ddl_for_engine(EngineKind::PostgreSql, Some("public"), "users", &ops).unwrap();
    assert_eq!(pg_ddl.len(), 3);
    assert!(pg_ddl[0].contains("ALTER TABLE \"public\".\"users\" ADD COLUMN \"email\" VARCHAR(255) NOT NULL;"));
    assert!(pg_ddl[1].contains("CREATE UNIQUE INDEX \"idx_users_email\" ON \"public\".\"users\" USING btree (\"email\");"));
    assert!(pg_ddl[2].contains("DROP COLUMN \"legacy\";"));
}

#[test]
fn grid_query_rewriter_handles_aliased_column_sort_filter_and_pagination() {
    let mut aliased_col = ColumnMeta::simple("rev_id", ColumnType::Integer, "BIGINT");
    aliased_col.original_name = Some("id".into());
    aliased_col.source_table = Some("resume_revision".into());
    let sort_asc = GridSortSpec::from_column(&aliased_col, SortDirection::Asc);
    assert_eq!(sort_asc.label_column(), "id");

    // Simple SELECT: uses `original_name` ("id") directly so `ORDER BY "id" ASC` executes accurately
    let base = "SELECT rr.id AS rev_id, rr.revision_status FROM resume_revision rr;";
    let pg = rewrite_query_for_grid(
        base,
        EngineKind::PostgreSql,
        Some("revision_status = 3"),
        Some(&sort_asc),
        Some(201),
        Some(200),
    );
    assert_eq!(
        pg,
        "SELECT rr.id AS rev_id, rr.revision_status FROM resume_revision rr WHERE (revision_status = 3) ORDER BY \"id\" ASC LIMIT 201 OFFSET 200"
    );

    // Existing WHERE clause is preserved and AND-ed with grid filter
    let with_where = "SELECT id AS rev_id FROM resume_revision WHERE active = 1 ORDER BY created_at DESC";
    let sort_desc = GridSortSpec::from_column(&aliased_col, SortDirection::Desc);
    let mysql = rewrite_query_for_grid(
        with_where,
        EngineKind::MySql,
        Some("revision_status = 3"),
        Some(&sort_desc),
        Some(201),
        None,
    );
    assert_eq!(
        mysql,
        "SELECT id AS rev_id FROM resume_revision WHERE (active = 1) AND (revision_status = 3) ORDER BY `id` DESC LIMIT 201"
    );

    // Complex query (UNION): safely wraps in derived table and orders by outer projection alias `rev_id`
    let union_sql = "SELECT id AS rev_id FROM t1 UNION SELECT id AS rev_id FROM t2";
    let wrapped = rewrite_query_for_grid(
        union_sql,
        EngineKind::PostgreSql,
        None,
        Some(&sort_asc),
        Some(201),
        None,
    );
    assert_eq!(
        wrapped,
        "SELECT * FROM (SELECT id AS rev_id FROM t1 UNION SELECT id AS rev_id FROM t2) AS _rbeaver_sub ORDER BY \"rev_id\" ASC LIMIT 201"
    );
}

#[test]
fn infers_dbeaver_style_result_tab_titles() {
    let mut col = ColumnMeta::simple("id", ColumnType::Integer, "INT");
    col.source_table = Some("resume_revision".into());
    assert_eq!(
        infer_result_tab_title("SELECT * FROM foo", &[col], 1),
        "resume_revision 1"
    );

    let plain_col = ColumnMeta::simple("id", ColumnType::Integer, "INT");
    assert_eq!(
        infer_result_tab_title("SELECT id FROM seeker.resume_revision rr", &[plain_col], 2),
        "resume_revision 2"
    );
    assert_eq!(infer_result_tab_title("SELECT 1", &[], 3), "Result 3");
}

#[test]
fn grid_cell_formatting_and_thousands_separators() {
    assert_eq!(format_number_with_separators("203848648"), "203,848,648");
    assert_eq!(format_number_with_separators("-1234567.89"), "-1,234,567.89");
    assert_eq!(format_number_with_separators("999"), "999");
    assert_eq!(format_number_with_separators("1.23e10"), "1.23e10");

    let cols = vec![
        ColumnMeta::simple("id", ColumnType::Integer, "BIGINT"),
        ColumnMeta::simple("note", ColumnType::Text, "TEXT"),
    ];
    let mut batch = ResultBatch::new(cols, 3);
    batch
        .push_row(vec![CellValue::Int(203_848_648), CellValue::Null])
        .unwrap();
    batch
        .push_row(vec![
            CellValue::Int(42),
            CellValue::Text("".into()),
        ])
        .unwrap();
    batch
        .push_row(vec![
            CellValue::Int(7),
            CellValue::Text("line1\nline2".into()),
        ])
        .unwrap();

    assert_eq!(format_cell_for_grid(&batch, 0, 0, true), "203,848,648");
    assert_eq!(format_cell_for_grid(&batch, 0, 0, false), "203848648");
    assert_eq!(format_cell_for_grid(&batch, 0, 1, true), "[NULL]");
    assert_eq!(format_cell_for_grid(&batch, 1, 1, true), "");
    assert_eq!(format_cell_for_grid(&batch, 2, 1, true), "line1 ↵ line2");
}

#[test]
fn streaming_export_csv_tsv_json_and_sql_insert() {
    let mut id_col = ColumnMeta::simple("rev_id", ColumnType::Integer, "BIGINT");
    id_col.original_name = Some("id".into());
    let cols = vec![
        id_col,
        ColumnMeta::simple("name", ColumnType::Text, "VARCHAR"),
        ColumnMeta::simple("active", ColumnType::Boolean, "BOOL"),
    ];
    let mut batch = ResultBatch::new(cols, 2);
    batch
        .push_row(vec![
            CellValue::Int(1),
            CellValue::Text("O'Reilly, \"Inc\"".into()),
            CellValue::Bool(true),
        ])
        .unwrap();
    batch
        .push_row(vec![CellValue::Int(2), CellValue::Null, CellValue::Bool(false)])
        .unwrap();

    // CSV
    let mut csv_out = Vec::new();
    let count = export_batch_to_writer(&batch, &ExportOptions::default(), &mut csv_out).unwrap();
    assert_eq!(count, 2);
    let csv_str = String::from_utf8(csv_out).unwrap();
    assert_eq!(
        csv_str,
        "rev_id,name,active\n1,\"O'Reilly, \"\"Inc\"\"\",true\n2,,false\n"
    );

    // TSV with literal NULL
    let mut tsv_out = Vec::new();
    let tsv_opts = ExportOptions {
        format: ExportFormat::Tsv,
        null_representation: "NULL".into(),
        ..ExportOptions::default()
    };
    export_batch_to_writer(&batch, &tsv_opts, &mut tsv_out).unwrap();
    let tsv_str = String::from_utf8(tsv_out).unwrap();
    assert!(tsv_str.contains("2\tNULL\tfalse\n"));

    // JSON
    let mut json_out = Vec::new();
    let json_opts = ExportOptions {
        format: ExportFormat::Json,
        ..ExportOptions::default()
    };
    export_batch_to_writer(&batch, &json_opts, &mut json_out).unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&json_out).unwrap();
    assert_eq!(parsed[0]["rev_id"], 1);
    assert_eq!(parsed[0]["active"], true);
    assert!(parsed[1]["name"].is_null());

    // SQL INSERT (PostgreSQL)
    let mut sql_out = Vec::new();
    let sql_opts = ExportOptions {
        format: ExportFormat::SqlInsert,
        table_name: "resume_revision".into(),
        schema_name: Some("seeker".into()),
        engine: EngineKind::PostgreSql,
        ..ExportOptions::default()
    };
    export_batch_to_writer(&batch, &sql_opts, &mut sql_out).unwrap();
    let sql_str = String::from_utf8(sql_out).unwrap();
    assert!(sql_str.contains(
        "INSERT INTO \"seeker\".\"resume_revision\" (\"id\", \"name\", \"active\") VALUES (1, 'O''Reilly, \"Inc\"', TRUE);"
    ));
    assert!(sql_str.contains("VALUES (2, NULL, FALSE);"));
}

#[test]
fn handles_50000_rows_with_low_memory_and_streaming_export() {
    let row_total = 50_000usize;
    let cols = vec![
        ColumnMeta::simple("id", ColumnType::Integer, "BIGINT"),
        ColumnMeta::simple("score", ColumnType::Float, "DOUBLE"),
        ColumnMeta::simple("status", ColumnType::Text, "VARCHAR(32)"),
    ];
    let mut batch = ResultBatch::new(cols, row_total);
    for i in 0..row_total {
        batch
            .push_row(vec![
                CellValue::Int(i as i64),
                CellValue::Float((i as f64) * 0.5),
                if i % 10 == 0 {
                    CellValue::Null
                } else {
                    CellValue::Text(CompactString::from("active"))
                },
            ])
            .unwrap();
    }

    assert_eq!(batch.row_count, row_total);
    // Compact columnar buffer for 50k rows (i64 + f64 + inline CompactString) should stay well under 8 MB
    let mem_bytes = batch.estimated_memory_bytes();
    assert!(
        mem_bytes < 8 * 1024 * 1024,
        "expected < 8 MB for 50k columnar rows, got {mem_bytes} bytes"
    );

    // Text mode column width sampling stays O(1)
    let widths = compute_text_column_widths(&batch, 200, 48, true);
    assert_eq!(widths.len(), 3);
    let sep = format_aligned_text_separator(&widths);
    assert!(sep.starts_with('+'));

    // Streaming CSV export of all 50,000 rows to a sink
    let mut sink = std::io::sink();
    let exported = export_batch_to_writer(&batch, &ExportOptions::default(), &mut sink).unwrap();
    assert_eq!(exported, row_total);
}

#[test]
fn grid_editability_enforces_read_only_single_table_and_primary_key() {
    use rbeaver_core::{GridEditability, ReadOnlyReason, check_grid_editability};

    let mut id_col = ColumnMeta::simple("rev_id", ColumnType::Integer, "BIGINT");
    id_col.original_name = Some("id".into());
    id_col.source_table = Some("resume_revision".into());
    id_col.source_schema = Some("seeker".into());
    id_col.is_primary_key = true;

    let mut name_col = ColumnMeta::simple("cv_file", ColumnType::Text, "VARCHAR(255)");
    name_col.source_table = Some("resume_revision".into());
    name_col.source_schema = Some("seeker".into());

    let batch = ResultBatch::new(vec![id_col.clone(), name_col.clone()], 1);

    // Read-only connection blocks edits
    assert_eq!(
        check_grid_editability(&batch, true, None),
        GridEditability::ReadOnly(ReadOnlyReason::ReadOnlyConnection)
    );

    // Valid single table with PK is editable
    let editable = check_grid_editability(&batch, false, None);
    let target = editable.target().expect("should be editable");
    assert_eq!(target.schema.as_deref(), Some("seeker"));
    assert_eq!(target.table, "resume_revision");
    assert_eq!(target.pk_column_indices, vec![0]);

    // Missing PK blocks edits
    let mut no_pk = id_col.clone();
    no_pk.is_primary_key = false;
    let no_pk_batch = ResultBatch::new(vec![no_pk, name_col.clone()], 1);
    assert_eq!(
        check_grid_editability(&no_pk_batch, false, None),
        GridEditability::ReadOnly(ReadOnlyReason::NoPrimaryKey)
    );

    // Multi-table JOIN blocks edits
    let mut other_tbl = name_col.clone();
    other_tbl.source_table = Some("users".into());
    let join_batch = ResultBatch::new(vec![id_col, other_tbl], 1);
    assert!(matches!(
        check_grid_editability(&join_batch, false, None),
        GridEditability::ReadOnly(ReadOnlyReason::MultipleTables(_))
    ));
}

#[test]
fn edit_buffer_diffing_and_dml_generation_for_mysql_and_postgres() {
    use rbeaver_core::{EditBuffer, check_grid_editability};

    let mut id_col = ColumnMeta::simple("rev_id", ColumnType::Integer, "BIGINT");
    id_col.original_name = Some("id".into());
    id_col.source_table = Some("resume_revision".into());
    id_col.source_schema = Some("seeker".into());
    id_col.is_primary_key = true;

    let mut cv_col = ColumnMeta::simple("cv_file", ColumnType::Text, "VARCHAR(255)");
    cv_col.source_table = Some("resume_revision".into());
    cv_col.source_schema = Some("seeker".into());

    let mut status_col = ColumnMeta::simple("status", ColumnType::Integer, "INT");
    status_col.source_table = Some("resume_revision".into());
    status_col.source_schema = Some("seeker".into());

    let mut batch = ResultBatch::new(vec![id_col, cv_col, status_col], 2);
    batch
        .push_row(vec![
            CellValue::Int(10),
            CellValue::Text("/cv/a.pdf".into()),
            CellValue::Int(1),
        ])
        .unwrap();
    batch
        .push_row(vec![
            CellValue::Int(20),
            CellValue::Text("/cv/b.pdf".into()),
            CellValue::Int(2),
        ])
        .unwrap();

    let target = check_grid_editability(&batch, false, None)
        .target()
        .unwrap()
        .clone();

    let mut buf = EditBuffer::new();
    assert!(!buf.has_changes());

    // Modify row 0, col 1 -> dirty; revert to original -> no longer dirty
    buf.set_cell(&batch, 0, 1, CellValue::Text("/cv/updated.pdf".into()));
    assert!(buf.is_cell_dirty(&batch, 0, 1));
    buf.set_cell(&batch, 0, 1, CellValue::Text("/cv/a.pdf".into()));
    assert!(!buf.is_cell_dirty(&batch, 0, 1));
    assert!(!buf.has_changes());

    // Stage: update row 0 (set cv_file = NULL, status = 3)
    buf.set_cell(&batch, 0, 1, CellValue::Null);
    buf.set_cell(&batch, 0, 2, CellValue::Int(3));

    // Stage: modify row 1 AND mark row 1 deleted -> should only emit DELETE (not UPDATE)
    buf.set_cell(&batch, 1, 2, CellValue::Int(99));
    buf.toggle_delete_row(&batch, 1);
    assert!(buf.is_row_deleted(&batch, 1));

    // Stage: add empty row and populate non-PK columns (NULL PK omitted for auto-increment)
    let new_idx = buf.add_empty_row(&batch);
    assert_eq!(new_idx, 2);
    assert!(buf.is_row_inserted(&batch, new_idx));
    buf.set_cell(&batch, new_idx, 1, CellValue::Text("/cv/new.pdf".into()));
    buf.set_cell(&batch, new_idx, 2, CellValue::Int(5));

    // Duplicate row 0 and immediately remove it via toggle_delete_row
    let dup_idx = buf.duplicate_row(&batch, 0).unwrap();
    assert_eq!(dup_idx, 3);
    assert!(buf.toggle_delete_row(&batch, dup_idx));
    assert_eq!(buf.total_display_rows(&batch), 3);

    let summary = buf.summary();
    assert_eq!(summary.updated_rows, 1);
    assert_eq!(summary.inserted_rows, 1);
    assert_eq!(summary.deleted_rows, 1);
    assert_eq!(summary.total_statements(), 3);

    // Verify PostgreSQL DML
    let pg_stmts = buf
        .generate_preview_sql(EngineKind::PostgreSql, &batch, &target)
        .unwrap();
    assert_eq!(pg_stmts.len(), 3);
    assert_eq!(
        pg_stmts[0],
        "UPDATE \"seeker\".\"resume_revision\" SET \"cv_file\" = NULL, \"status\" = 3 WHERE \"id\" = 10;"
    );
    assert_eq!(
        pg_stmts[1],
        "INSERT INTO \"seeker\".\"resume_revision\" (\"cv_file\", \"status\") VALUES ('/cv/new.pdf', 5);"
    );
    assert_eq!(
        pg_stmts[2],
        "DELETE FROM \"seeker\".\"resume_revision\" WHERE \"id\" = 20;"
    );

    // Verify MySQL DML
    let mysql_stmts = buf
        .generate_preview_sql(EngineKind::MySql, &batch, &target)
        .unwrap();
    assert_eq!(mysql_stmts.len(), 3);
    assert_eq!(
        mysql_stmts[0],
        "UPDATE `seeker`.`resume_revision` SET `cv_file` = NULL, `status` = 3 WHERE `id` = 10;"
    );
    assert_eq!(
        mysql_stmts[1],
        "INSERT INTO `seeker`.`resume_revision` (`cv_file`, `status`) VALUES ('/cv/new.pdf', 5);"
    );
    assert_eq!(
        mysql_stmts[2],
        "DELETE FROM `seeker`.`resume_revision` WHERE `id` = 20;"
    );

    // Cancel clears all staged state
    buf.clear();
    assert!(!buf.has_changes());
    assert_eq!(buf.total_display_rows(&batch), 2);
}

#[test]
fn value_parsers_and_formatters_handle_json_hex_and_primitives() {
    use rbeaver_core::{format_hex_dump, looks_like_json, parse_cell_input, try_pretty_json};

    assert_eq!(
        parse_cell_input("1,234", ColumnType::Integer).unwrap(),
        CellValue::Int(1234)
    );
    assert!(parse_cell_input("abc", ColumnType::Integer).is_err());
    assert_eq!(
        parse_cell_input("TRUE", ColumnType::Boolean).unwrap(),
        CellValue::Bool(true)
    );
    assert_eq!(
        parse_cell_input("0x4869", ColumnType::Binary).unwrap(),
        CellValue::Bytes(bytes::Bytes::from_static(b"Hi"))
    );

    assert!(looks_like_json("  {\"a\": 1} "));
    assert!(!looks_like_json("plain text"));
    let pretty = try_pretty_json("{\"a\":1,\"b\":[2,3]}").unwrap();
    assert!(pretty.contains("\n"));
    assert!(try_pretty_json("{bad json").is_err());

    let dump = format_hex_dump(b"Hello");
    assert!(dump.contains("00000000"));
    assert!(dump.contains("48 65 6C 6C 6F"));
    assert!(dump.contains("|Hello|"));
}

#[test]
fn table_schema_buffer_stages_and_generates_mysql_and_postgres_ddl() {
    use rbeaver_core::{
        RowDiffState, TableSchemaBuffer, combine_data_type_and_length, format_bytes,
        split_data_type_and_length,
    };

    assert_eq!(format_bytes(512), "512 B");
    assert_eq!(format_bytes(2048), "2.0 KB");
    assert_eq!(format_bytes(5 * 1024 * 1024), "5.00 MB");

    assert_eq!(
        split_data_type_and_length("varchar(255)"),
        ("varchar".to_string(), "255".to_string())
    );
    assert_eq!(
        split_data_type_and_length("int(11) unsigned"),
        ("int unsigned".to_string(), "11".to_string())
    );
    assert_eq!(combine_data_type_and_length("varchar", "255"), "varchar(255)");
    assert_eq!(
        combine_data_type_and_length("int unsigned", "11"),
        "int(11) unsigned"
    );

    let base_cols = vec![
        ColumnDefinition {
            name: "id".into(),
            data_type: "bigint".into(),
            nullable: false,
            default_value: None,
            is_primary_key: true,
            is_auto_increment: true,
            extra: None,
            comment: None,
            ordinal_position: 1,
        },
        ColumnDefinition {
            name: "status".into(),
            data_type: "varchar(32)".into(),
            nullable: true,
            default_value: Some("'draft'".into()),
            is_primary_key: false,
            is_auto_increment: false,
            extra: None,
            comment: None,
            ordinal_position: 2,
        },
        ColumnDefinition {
            name: "obsolete".into(),
            data_type: "text".into(),
            nullable: true,
            default_value: None,
            is_primary_key: false,
            is_auto_increment: false,
            extra: None,
            comment: None,
            ordinal_position: 3,
        },
    ];
    let base_idxs = vec![IndexInfo {
        name: "idx_old".into(),
        table_name: "resumes".into(),
        columns: vec!["obsolete".into()],
        is_unique: false,
        is_primary: false,
        index_type: Some("BTREE".into()),
        comment: None,
    }];

    let mut buf = TableSchemaBuffer::new();
    assert!(!buf.is_dirty());

    // 1. Add column
    buf.stage_add_column(
        ColumnDefinition {
            name: "score".into(),
            data_type: "int".into(),
            nullable: false,
            default_value: Some("0".into()),
            is_primary_key: false,
            is_auto_increment: false,
            extra: None,
            comment: Some("Match score".into()),
            ordinal_position: 4,
        },
        Some("status".into()),
    );

    // 2. Modify column (rename + NOT NULL)
    let mut modified_status = base_cols[1].clone();
    modified_status.name = "revision_status".into();
    modified_status.nullable = false;
    buf.stage_modify_column("status".into(), modified_status, Some(&base_cols[1]));

    // 3. Drop column
    buf.stage_drop_column("obsolete");

    // 4. Add composite index with DESC order + Drop old index
    buf.stage_add_index(IndexInfo {
        name: "idx_resumes_status_score".into(),
        table_name: "resumes".into(),
        columns: vec!["revision_status ASC".into(), "score DESC".into()],
        is_unique: true,
        is_primary: false,
        index_type: Some("BTREE".into()),
        comment: Some("Fast lookup".into()),
    });
    buf.stage_drop_index("idx_old");

    let summary = buf.summary();
    assert_eq!(summary.added_columns, 1);
    assert_eq!(summary.modified_columns, 1);
    assert_eq!(summary.dropped_columns, 1);
    assert_eq!(summary.added_indexes, 1);
    assert_eq!(summary.dropped_indexes, 1);

    let eff_cols = buf.effective_columns(&base_cols);
    assert_eq!(eff_cols.len(), 4);
    assert_eq!(eff_cols[0].state, RowDiffState::Unchanged);
    assert_eq!(eff_cols[1].state, RowDiffState::Modified);
    assert_eq!(eff_cols[1].column.name, "revision_status");
    assert_eq!(eff_cols[2].state, RowDiffState::Dropped);
    assert_eq!(eff_cols[3].state, RowDiffState::Added);
    assert_eq!(eff_cols[3].column.name, "score");

    let eff_idxs = buf.effective_indexes(&base_idxs);
    assert_eq!(eff_idxs.len(), 2);
    assert_eq!(eff_idxs[0].state, RowDiffState::Dropped);
    assert_eq!(eff_idxs[1].state, RowDiffState::Added);

    // MySQL DDL verification
    let mysql_ddl = buf
        .generate_preview_sql(EngineKind::MySql, Some("seeker"), "resumes")
        .unwrap();
    assert_eq!(mysql_ddl.len(), 5);
    assert_eq!(
        mysql_ddl[0],
        "ALTER TABLE `seeker`.`resumes` ADD COLUMN `score` int NOT NULL DEFAULT 0 COMMENT 'Match score' AFTER `status`;"
    );
    assert_eq!(
        mysql_ddl[1],
        "ALTER TABLE `seeker`.`resumes` CHANGE COLUMN `status` `revision_status` varchar(32) NOT NULL DEFAULT 'draft';"
    );
    assert_eq!(
        mysql_ddl[2],
        "ALTER TABLE `seeker`.`resumes` DROP COLUMN `obsolete`;"
    );
    assert_eq!(
        mysql_ddl[3],
        "ALTER TABLE `seeker`.`resumes` ADD UNIQUE INDEX `idx_resumes_status_score` (`revision_status` ASC, `score` DESC) COMMENT 'Fast lookup';"
    );
    assert_eq!(
        mysql_ddl[4],
        "ALTER TABLE `seeker`.`resumes` DROP INDEX `idx_old`;"
    );

    // PostgreSQL DDL verification
    let pg_ddl = buf
        .generate_preview_sql(EngineKind::PostgreSql, Some("public"), "resumes")
        .unwrap();
    assert!(pg_ddl[0].contains("ALTER TABLE \"public\".\"resumes\" ADD COLUMN \"score\" int NOT NULL DEFAULT 0;"));
    assert!(pg_ddl.iter().any(|s| s == "ALTER TABLE \"public\".\"resumes\" RENAME COLUMN \"status\" TO \"revision_status\";"));
    assert!(pg_ddl.iter().any(|s| s == "ALTER TABLE \"public\".\"resumes\" ALTER COLUMN \"revision_status\" SET NOT NULL;"));
    assert!(pg_ddl.iter().any(|s| s == "ALTER TABLE \"public\".\"resumes\" DROP COLUMN \"obsolete\";"));
    assert!(pg_ddl.iter().any(|s| s == "CREATE UNIQUE INDEX \"idx_resumes_status_score\" ON \"public\".\"resumes\" USING BTREE (\"revision_status\" ASC, \"score\" DESC);"));
    assert!(pg_ddl.iter().any(|s| s == "DROP INDEX \"public\".\"idx_old\";"));

    // Toggling drop on a newly added column removes it cleanly
    buf.stage_drop_column("score");
    assert_eq!(buf.summary().added_columns, 0);
    buf.clear();
    assert!(!buf.is_dirty());
}

#[test]
fn core_error_is_connection_lost_classification() {
    assert!(CoreError::ConnectionClosed("EOF".into()).is_connection_lost());
    assert!(CoreError::ConnectionFailed("refused".into()).is_connection_lost());
    assert!(CoreError::TunnelError("ssh dropped".into()).is_connection_lost());
    assert!(!CoreError::Cancelled.is_connection_lost());
    assert!(!CoreError::ReadOnlyViolation("read only".into()).is_connection_lost());
    assert!(
        !CoreError::QueryFailed {
            message: "syntax error".into(),
            code: Some("1064".into()),
            sql_state: Some("42000".into()),
        }
        .is_connection_lost()
    );
}

#[test]
fn mysql_sql_literal_escapes_backslashes_for_json_while_postgres_preserves_them() {
    let json_val = CellValue::Text(CompactString::from(
        r#"{"msg":"line1\nline2","path":"C:\\data","quote":"O'Brien"}"#,
    ));

    let mysql_lit = json_val.to_sql_literal(EngineKind::MySql);
    assert_eq!(
        mysql_lit,
        r#"'{"msg":"line1\\nline2","path":"C:\\\\data","quote":"O''Brien"}'"#
    );

    let mariadb_lit = json_val.to_sql_literal(EngineKind::MariaDb);
    assert_eq!(mariadb_lit, mysql_lit);

    let pg_lit = json_val.to_sql_literal(EngineKind::PostgreSql);
    assert_eq!(
        pg_lit,
        r#"'{"msg":"line1\nline2","path":"C:\\data","quote":"O''Brien"}'"#
    );
}

#[test]
fn hex_dump_truncates_large_binary_and_cell_edit_guard_blocks_unsafe_edits() {
    use rbeaver_core::{
        MAX_HEX_DUMP_BYTES, MAX_INLINE_BINARY_EDIT_BYTES, UNSUPPORTED_BINARY_FALLBACK_PREFIX,
        cell_edit_block_reason, format_hex_dump,
    };

    let oversized = vec![0xABu8; MAX_HEX_DUMP_BYTES + 128];
    let dump = format_hex_dump(&oversized);
    assert!(dump.contains("... truncated (showing first"));
    assert!(dump.contains(&(MAX_HEX_DUMP_BYTES + 128).to_string()));

    // Geometry column is blocked
    let geom_meta = ColumnMeta::simple("loc", ColumnType::Binary, "GEOMETRY");
    assert!(
        cell_edit_block_reason(&geom_meta, &CellValue::Bytes(Bytes::from_static(&[1, 2]))).is_some()
    );

    // Oversized BLOB/bytea is blocked, small BLOB is allowed
    let blob_meta = ColumnMeta::simple("payload", ColumnType::Binary, "LONGBLOB");
    assert!(
        cell_edit_block_reason(&blob_meta, &CellValue::Bytes(Bytes::from_static(&[0xDE, 0xAD])))
            .is_none()
    );
    assert!(
        cell_edit_block_reason(
            &blob_meta,
            &CellValue::Bytes(Bytes::from(vec![0u8; MAX_INLINE_BINARY_EDIT_BYTES + 1]))
        )
        .is_some()
    );

    // Unsupported PG binary fallback text is blocked
    let range_meta = ColumnMeta::simple("span", ColumnType::Unknown, "int4range");
    let fallback_val = CellValue::Text(CompactString::from(format!(
        "{UNSUPPORTED_BINARY_FALLBACK_PREFIX} int4range, 17 bytes] 0x0200"
    )));
    assert!(cell_edit_block_reason(&range_meta, &fallback_val).is_some());

    // Normal text column is editable
    let text_meta = ColumnMeta::simple("status", ColumnType::Text, "ENUM");
    assert!(
        cell_edit_block_reason(&text_meta, &CellValue::Text(CompactString::from("active")))
            .is_none()
    );
}
