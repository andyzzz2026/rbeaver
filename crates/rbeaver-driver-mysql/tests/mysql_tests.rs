use bytes::Bytes;
use compact_str::CompactString;
use mysql_async::Value;
use mysql_async::consts::{ColumnFlags, ColumnType as MySqlColType};
use rbeaver_core::{
    CellValue, ColumnDefinition, ColumnType, ConnectionConfig, ConnectionSecrets, DatabaseDriver,
    EngineKind, IndexInfo, QueryRequest, RowDmlOp, SchemaDiffOp,
};
use rbeaver_driver_mysql::{
    MySqlDriver, generate_mysql_ddl, generate_mysql_dml, map_mysql_column_type,
    mysql_value_to_cell,
};
use tokio_util::sync::CancellationToken;

#[test]
fn mysql_ddl_add_modify_drop_column_and_index() {
    let add_col = SchemaDiffOp::AddColumn {
        column: ColumnDefinition {
            name: "email".to_string(),
            data_type: "VARCHAR(255)".to_string(),
            nullable: false,
            default_value: Some("''".to_string()),
            is_primary_key: false,
            is_auto_increment: false,
            extra: None,
            comment: Some("User email".to_string()),
            ordinal_position: 3,
        },
        after: Some("name".to_string()),
    };

    let modify_same_name = SchemaDiffOp::ModifyColumn {
        old_name: "email".to_string(),
        new_column: ColumnDefinition {
            name: "email".to_string(),
            data_type: "VARCHAR(320)".to_string(),
            nullable: true,
            default_value: None,
            is_primary_key: false,
            is_auto_increment: false,
            extra: None,
            comment: None,
            ordinal_position: 3,
        },
    };

    let rename_col = SchemaDiffOp::ModifyColumn {
        old_name: "email".to_string(),
        new_column: ColumnDefinition {
            name: "primary_email".to_string(),
            data_type: "VARCHAR(320)".to_string(),
            nullable: false,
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
            index_type: Some("BTREE".to_string()),
            comment: None,
        },
    };

    let drop_idx = SchemaDiffOp::DropIndex {
        index_name: "idx_users_legacy".to_string(),
    };

    let stmts = generate_mysql_ddl(
        Some("app_db"),
        "users",
        &[
            add_col,
            modify_same_name,
            rename_col,
            drop_col,
            add_idx,
            drop_idx,
        ],
    )
    .expect("MySQL DDL generation should succeed");

    assert_eq!(
        stmts,
        vec![
            "ALTER TABLE `app_db`.`users` ADD COLUMN `email` VARCHAR(255) NOT NULL DEFAULT '' COMMENT 'User email' AFTER `name`;",
            "ALTER TABLE `app_db`.`users` MODIFY COLUMN `email` VARCHAR(320) NULL;",
            "ALTER TABLE `app_db`.`users` CHANGE COLUMN `email` `primary_email` VARCHAR(320) NOT NULL;",
            "ALTER TABLE `app_db`.`users` DROP COLUMN `legacy_flag`;",
            "ALTER TABLE `app_db`.`users` ADD UNIQUE INDEX `idx_users_email` (`primary_email`);",
            "ALTER TABLE `app_db`.`users` DROP INDEX `idx_users_legacy`;",
        ]
    );
}

#[test]
fn mysql_dml_update_insert_delete() {
    let ops = vec![
        RowDmlOp::Update {
            key_columns: vec![
                ("id".to_string(), CellValue::Int(42)),
                ("deleted_at".to_string(), CellValue::Null),
            ],
            changes: vec![
                ("name".to_string(), CellValue::Text(CompactString::from("O'Reilly"))),
                ("active".to_string(), CellValue::Bool(true)),
                ("avatar".to_string(), CellValue::Bytes(Bytes::from_static(&[0xDE, 0xAD]))),
            ],
        },
        RowDmlOp::Insert {
            values: vec![
                ("name".to_string(), CellValue::Text(CompactString::from("Alice"))),
                ("score".to_string(), CellValue::Int(100)),
            ],
        },
        RowDmlOp::Delete {
            key_columns: vec![("id".to_string(), CellValue::Int(99))],
        },
    ];

    let stmts = generate_mysql_dml(Some("app_db"), "users", &ops)
        .expect("MySQL DML generation should succeed");

    assert_eq!(
        stmts,
        vec![
            "UPDATE `app_db`.`users` SET `name` = 'O''Reilly', `active` = TRUE, `avatar` = X'DEAD' WHERE `id` = 42 AND `deleted_at` IS NULL;",
            "INSERT INTO `app_db`.`users` (`name`, `score`) VALUES ('Alice', 100);",
            "DELETE FROM `app_db`.`users` WHERE `id` = 99;",
        ]
    );
}

#[test]
fn mysql_type_mapping_and_value_conversion() {
    assert_eq!(
        map_mysql_column_type(MySqlColType::MYSQL_TYPE_LONG, ColumnFlags::empty()),
        (ColumnType::Integer, CompactString::from("INT"))
    );
    assert_eq!(
        map_mysql_column_type(MySqlColType::MYSQL_TYPE_LONGLONG, ColumnFlags::UNSIGNED_FLAG),
        (ColumnType::Decimal, CompactString::from("BIGINT UNSIGNED"))
    );
    assert_eq!(
        map_mysql_column_type(MySqlColType::MYSQL_TYPE_JSON, ColumnFlags::empty()),
        (ColumnType::Json, CompactString::from("JSON"))
    );
    assert_eq!(
        map_mysql_column_type(MySqlColType::MYSQL_TYPE_BLOB, ColumnFlags::BINARY_FLAG),
        (ColumnType::Binary, CompactString::from("BLOB"))
    );
    assert_eq!(
        map_mysql_column_type(MySqlColType::MYSQL_TYPE_BLOB, ColumnFlags::empty()),
        (ColumnType::Text, CompactString::from("TEXT"))
    );

    assert_eq!(
        mysql_value_to_cell(Value::NULL, ColumnType::Integer),
        CellValue::Null
    );
    assert_eq!(
        mysql_value_to_cell(Value::Bytes(b"12345".to_vec()), ColumnType::Integer),
        CellValue::Int(12345)
    );
    assert_eq!(
        mysql_value_to_cell(
            Value::Date(2026, 12, 28, 17, 5, 9, 0),
            ColumnType::DateTime
        ),
        CellValue::Text(CompactString::from("2026-12-28 17:05:09"))
    );
    assert_eq!(
        mysql_value_to_cell(Value::Time(true, 1, 2, 3, 4, 0), ColumnType::Time),
        CellValue::Text(CompactString::from("-26:03:04"))
    );
}

/// Live integration test gated behind `RBEAVER_TEST_MYSQL_URL`
/// (format: `mysql://user:pass@host:3306/database`).
#[tokio::test]
#[ignore = "requires live MySQL/MariaDB server via RBEAVER_TEST_MYSQL_URL"]
async fn mysql_live_connect_metadata_streaming_and_tx() {
    let url = std::env::var("RBEAVER_TEST_MYSQL_URL")
        .expect("set RBEAVER_TEST_MYSQL_URL to run live MySQL integration test");
    let opts = mysql_async::Opts::from_url(&url).expect("valid MySQL URL");

    let mut config = ConnectionConfig::new(
        "Live MySQL",
        EngineKind::MySql,
        opts.ip_or_hostname().to_string(),
        opts.user().unwrap_or("root").to_string(),
    );
    config.port = opts.tcp_port();
    config.default_database = opts.db_name().map(str::to_string);

    let secrets = ConnectionSecrets {
        db_password: opts.pass().map(str::to_string),
        ..Default::default()
    };

    let driver = MySqlDriver::mysql();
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
        .execute_query(QueryRequest::new("SELECT 1 AS n, 'hello' AS greeting"), CancellationToken::new())
        .await
        .expect("query should succeed");
    assert_eq!(batch.row_count, 1);
    assert!(!batch.has_more);

    session.set_auto_commit(false).await.expect("disable autocommit");
    session.rollback().await.expect("rollback");
    session.set_auto_commit(true).await.expect("enable autocommit");
    session.close().await.expect("close");
}
