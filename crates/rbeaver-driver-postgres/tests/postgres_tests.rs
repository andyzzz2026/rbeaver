use bytes::Bytes;
use compact_str::CompactString;
use rbeaver_core::{
    CellValue, ColumnDefinition, ColumnType, ConnectionConfig, ConnectionSecrets, DatabaseDriver,
    EngineKind, ForeignKeyInfo, IndexInfo, QueryRequest, RowDmlOp, SchemaDiffOp,
};
use rbeaver_driver_postgres::{
    PostgresDriver, decode_pg_numeric_binary, generate_postgres_ddl, generate_postgres_dml,
    map_pg_type, reconstruct_create_table_ddl,
};
use tokio_postgres::types::Type;
use tokio_util::sync::CancellationToken;

#[test]
fn postgres_ddl_add_modify_drop_column_and_index() {
    let add_col = SchemaDiffOp::AddColumn {
        column: ColumnDefinition {
            name: "email".to_string(),
            data_type: "varchar(255)".to_string(),
            nullable: false,
            default_value: Some("''".to_string()),
            is_primary_key: false,
            is_auto_increment: false,
            extra: None,
            comment: None,
            ordinal_position: 3,
        },
        after: None,
    };

    let modify_col = SchemaDiffOp::ModifyColumn {
        old_name: "email".to_string(),
        new_column: ColumnDefinition {
            name: "primary_email".to_string(),
            data_type: "text".to_string(),
            nullable: true,
            default_value: None,
            is_primary_key: false,
            is_auto_increment: false,
            extra: None,
            comment: None,
            ordinal_position: 3,
        },
    };

    let drop_col = SchemaDiffOp::DropColumn {
        column_name: "legacy_flag".to_string(),
    };

    let add_idx = SchemaDiffOp::AddIndex {
        index: IndexInfo {
            name: "idx_users_email".to_string(),
            table_name: "users".to_string(),
            columns: vec!["primary_email".to_string()],
            is_unique: true,
            is_primary: false,
            index_type: Some("btree".to_string()),
            comment: None,
        },
    };

    let drop_idx = SchemaDiffOp::DropIndex {
        index_name: "idx_users_legacy".to_string(),
    };

    let stmts = generate_postgres_ddl(
        Some("public"),
        "users",
        &[add_col, modify_col, drop_col, add_idx, drop_idx],
    )
    .expect("PostgreSQL DDL generation should succeed");

    assert_eq!(
        stmts,
        vec![
            r#"ALTER TABLE "public"."users" ADD COLUMN "email" varchar(255) NOT NULL DEFAULT '';"#,
            r#"ALTER TABLE "public"."users" RENAME COLUMN "email" TO "primary_email";"#,
            r#"ALTER TABLE "public"."users" ALTER COLUMN "primary_email" TYPE text;"#,
            r#"ALTER TABLE "public"."users" ALTER COLUMN "primary_email" DROP NOT NULL;"#,
            r#"ALTER TABLE "public"."users" ALTER COLUMN "primary_email" DROP DEFAULT;"#,
            r#"ALTER TABLE "public"."users" DROP COLUMN "legacy_flag";"#,
            r#"CREATE UNIQUE INDEX "idx_users_email" ON "public"."users" USING btree ("primary_email");"#,
            r#"DROP INDEX "public"."idx_users_legacy";"#,
        ]
    );
}

#[test]
fn postgres_dml_update_insert_delete() {
    let ops = vec![
        RowDmlOp::Update {
            key_columns: vec![
                ("id".to_string(), CellValue::Int(7)),
                ("tenant".to_string(), CellValue::Null),
            ],
            changes: vec![
                ("name".to_string(), CellValue::Text(CompactString::from("D'Angelo"))),
                ("raw".to_string(), CellValue::Bytes(Bytes::from_static(&[0xCA, 0xFE]))),
            ],
        },
        RowDmlOp::Insert {
            values: vec![
                ("name".to_string(), CellValue::Text(CompactString::from("Bob"))),
                ("active".to_string(), CellValue::Bool(false)),
            ],
        },
        RowDmlOp::Delete {
            key_columns: vec![("id".to_string(), CellValue::Int(12))],
        },
    ];

    let stmts = generate_postgres_dml(Some("public"), "users", &ops)
        .expect("PostgreSQL DML generation should succeed");

    assert_eq!(
        stmts,
        vec![
            r#"UPDATE "public"."users" SET "name" = 'D''Angelo', "raw" = '\xCAFE' WHERE "id" = 7 AND "tenant" IS NULL;"#,
            r#"INSERT INTO "public"."users" ("name", "active") VALUES ('Bob', FALSE);"#,
            r#"DELETE FROM "public"."users" WHERE "id" = 12;"#,
        ]
    );
}

#[test]
fn postgres_type_mapping_and_numeric_binary_decoder() {
    assert_eq!(
        map_pg_type(&Type::BOOL),
        (ColumnType::Boolean, CompactString::from("bool"))
    );
    assert_eq!(
        map_pg_type(&Type::INT8),
        (ColumnType::Integer, CompactString::from("int8"))
    );
    assert_eq!(
        map_pg_type(&Type::FLOAT8),
        (ColumnType::Float, CompactString::from("float8"))
    );
    assert_eq!(
        map_pg_type(&Type::NUMERIC),
        (ColumnType::Decimal, CompactString::from("numeric"))
    );
    assert_eq!(
        map_pg_type(&Type::JSONB),
        (ColumnType::Json, CompactString::from("jsonb"))
    );
    assert_eq!(
        map_pg_type(&Type::UUID),
        (ColumnType::Uuid, CompactString::from("uuid"))
    );
    assert_eq!(
        map_pg_type(&Type::TIMESTAMPTZ),
        (ColumnType::Timestamp, CompactString::from("timestamptz"))
    );
    assert_eq!(
        map_pg_type(&Type::BYTEA),
        (ColumnType::Binary, CompactString::from("bytea"))
    );

    // Encode -12345.67 in PG binary NUMERIC:
    // ndigits=3, weight=1, sign=0x4000 (neg), dscale=2, digits=[1, 2345, 6700]
    let mut raw = Vec::new();
    raw.extend_from_slice(&3i16.to_be_bytes());
    raw.extend_from_slice(&1i16.to_be_bytes());
    raw.extend_from_slice(&0x4000u16.to_be_bytes());
    raw.extend_from_slice(&2u16.to_be_bytes());
    raw.extend_from_slice(&1i16.to_be_bytes());
    raw.extend_from_slice(&2345i16.to_be_bytes());
    raw.extend_from_slice(&6700i16.to_be_bytes());
    assert_eq!(
        decode_pg_numeric_binary(&raw).as_deref(),
        Some("-12345.67")
    );

    // Encode 0.0005: ndigits=1, weight=-1, sign=0, dscale=4, digits=[5]
    let mut small = Vec::new();
    small.extend_from_slice(&1i16.to_be_bytes());
    small.extend_from_slice(&(-1i16).to_be_bytes());
    small.extend_from_slice(&0u16.to_be_bytes());
    small.extend_from_slice(&4u16.to_be_bytes());
    small.extend_from_slice(&5i16.to_be_bytes());
    assert_eq!(
        decode_pg_numeric_binary(&small).as_deref(),
        Some("0.0005")
    );
}

#[test]
fn postgres_reconstructs_create_table_ddl() {
    let cols = vec![
        ColumnDefinition {
            name: "id".to_string(),
            data_type: "bigint".to_string(),
            nullable: false,
            default_value: None,
            is_primary_key: true,
            is_auto_increment: true,
            extra: None,
            comment: None,
            ordinal_position: 1,
        },
        ColumnDefinition {
            name: "org_id".to_string(),
            data_type: "bigint".to_string(),
            nullable: false,
            default_value: None,
            is_primary_key: false,
            is_auto_increment: false,
            extra: None,
            comment: None,
            ordinal_position: 2,
        },
    ];
    let idxs = vec![IndexInfo {
        name: "idx_users_org".to_string(),
        table_name: "users".to_string(),
        columns: vec!["org_id".to_string()],
        is_unique: false,
        is_primary: false,
        index_type: Some("btree".to_string()),
        comment: None,
    }];
    let fks = vec![ForeignKeyInfo {
        name: "fk_users_org".to_string(),
        table_name: "users".to_string(),
        columns: vec!["org_id".to_string()],
        referenced_schema: Some("public".to_string()),
        referenced_table: "orgs".to_string(),
        referenced_columns: vec!["id".to_string()],
        on_update: Some("NO ACTION".to_string()),
        on_delete: Some("CASCADE".to_string()),
    }];

    let ddl = reconstruct_create_table_ddl(Some("public"), "users", &cols, &idxs, &fks);
    assert!(ddl.contains(r#"CREATE TABLE "public"."users""#));
    assert!(ddl.contains(r#"PRIMARY KEY ("id")"#));
    assert!(ddl.contains(r#"FOREIGN KEY ("org_id") REFERENCES "public"."orgs" ("id") ON DELETE CASCADE"#));
    assert!(ddl.contains(r#"CREATE INDEX "idx_users_org" ON "public"."users" USING btree ("org_id");"#));
}

/// Live integration test gated behind `RBEAVER_TEST_PG_URL`
/// (format: `postgres://user:pass@host:5432/database`).
#[tokio::test]
#[ignore = "requires live PostgreSQL server via RBEAVER_TEST_PG_URL"]
async fn postgres_live_connect_metadata_streaming_and_tx() {
    let url = std::env::var("RBEAVER_TEST_PG_URL")
        .expect("set RBEAVER_TEST_PG_URL to run live PostgreSQL integration test");
    let parsed: tokio_postgres::Config = url.parse().expect("valid PostgreSQL URL");

    let host = match parsed.get_hosts().first() {
        Some(tokio_postgres::config::Host::Tcp(h)) => h.clone(),
        _ => "127.0.0.1".to_string(),
    };
    let port = parsed.get_ports().first().copied().unwrap_or(5432);

    let mut config = ConnectionConfig::new(
        "Live PG",
        EngineKind::PostgreSql,
        host,
        parsed.get_user().unwrap_or("postgres").to_string(),
    );
    config.port = port;
    config.default_database = parsed.get_dbname().map(str::to_string);

    let secrets = ConnectionSecrets {
        db_password: parsed
            .get_password()
            .map(|b| String::from_utf8_lossy(b).into_owned()),
        ..Default::default()
    };

    let driver = PostgresDriver::new();
    let session = driver
        .connect(&config, &secrets)
        .await
        .expect("connect should succeed");
    session.ping().await.expect("ping should succeed");
    assert!(!session.server_version().is_empty());

    let dbs = session
        .list_databases()
        .await
        .expect("list_databases should succeed");
    assert!(!dbs.is_empty());

    let batch = session
        .execute_query(
            QueryRequest::new("SELECT 1 AS n, 'hello'::text AS greeting"),
            CancellationToken::new(),
        )
        .await
        .expect("query should succeed");
    assert_eq!(batch.row_count, 1);
    assert!(!batch.has_more);

    session.set_auto_commit(false).await.expect("disable autocommit");
    session.rollback().await.expect("rollback");
    session.set_auto_commit(true).await.expect("enable autocommit");
    session.close().await.expect("close");
}
