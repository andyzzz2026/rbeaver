# Phase 02 — SSH Tunnel + MySQL/MariaDB & PostgreSQL Drivers

- **Status:** `DONE`
- **Completed:** 2026-12-28
- **Prerequisites:** Phase 01 (`DONE`)
- **Target Scope:** Implement Pure-Rust SSH Tunneling (`russh`) and the two built-in Pure-Rust database drivers (`mysql_async` for MySQL/MariaDB and `tokio-postgres` + `rustls` for PostgreSQL) adhering strictly to `DatabaseSession` in `rbeaver-core`.

## Deliverables

1. **SSH Tunnel Engine (`crates/rbeaver-core/src/ssh.rs`):**
   - Pure-Rust SSH client using `russh` that binds an ephemeral local TCP listener (`127.0.0.1:0`) and forwards connections via `direct-tcpip` to `(remote_db_host, remote_db_port)`.
   - Supports **Password** auth and **Private Key** auth (OpenSSH / PEM, optional passphrase).
   - Graceful shutdown on `Drop` / session close so no orphaned sockets or tasks remain.
2. **MySQL / MariaDB Driver (`crates/rbeaver-driver-mysql`):**
   - Uses `mysql_async` with Pure-Rust TLS (`rustls`) and optional `SshTunnel`.
   - Implements `DatabaseSession`:
     - `list_databases` (`SHOW DATABASES`), `list_tables` (`information_schema.TABLES` returning `engine`, `auto_increment`, `table_rows`, `data_length`, `collation`, `comment`), `list_views`, `list_columns`, `list_indexes`, `list_triggers`, `list_routines`, `list_events`, `table_ddl` (`SHOW CREATE TABLE`).
     - Streaming `execute_query`: fetches up to `fetch_limit` (default 200) rows into `ColumnBuffer`, captures `org_name` & `org_table` in `ColumnMeta` (essential for server-side `Order by <original_col>` and inline `UPDATE`!), detects `has_more`, measures `execution_time_ms` and `fetch_time_ms`.
     - Cancellation via `CancellationToken` issuing `KILL QUERY <connection_id>` on a control connection.
     - `set_active_database` (`USE ...`), `set_auto_commit`, `commit`, `rollback`.
     - MySQL/MariaDB dialect DDL generator for `SchemaDiffOp` (`AddColumn`, `ModifyColumn`, `DropColumn`, `AddIndex`, `DropIndex`) and DML generator for inline row edits.
3. **PostgreSQL Driver (`crates/rbeaver-driver-postgres`):**
   - Uses `tokio-postgres` + `tokio-postgres-rustls` + optional `SshTunnel`.
   - Implements `DatabaseSession`:
     - `list_databases` (`pg_database`) & schemas (`information_schema.schemata` / `pg_namespace`), `list_tables` (`pg_class` + `pg_stat_user_tables`), `list_views`, `list_columns` (`pg_attribute` + PK detection via `pg_index`), `list_indexes` (`pg_indexes` / `pg_index`), `list_sequences`, `list_triggers`, `list_routines`, DDL reconstruction.
     - Streaming `execute_query` via `query_raw` (portal/stream capped at `fetch_limit` = 200), resolving `table_oid` + `column_id` back to original column name/table/PK flag, decoding all common PG types (INT2/4/8, FLOAT4/8, NUMERIC, BOOL, TEXT/VARCHAR/CHAR, UUID, JSON/JSONB, TIMESTAMP/TIMESTAMPTZ/DATE/TIME, BYTEA, Arrays, fallback text).
     - Cancellation via `tokio_postgres::CancelToken`.
     - Transactions (`BEGIN`, `COMMIT`, `ROLLBACK`, auto-commit tracking).
     - PostgreSQL dialect DDL & DML SQL generators.
4. **Tests:**
   - Unit tests for dialect DDL/DML SQL generation and type mapping in both driver crates.
   - Gated integration tests (`#[ignore]` or env-var driven `RBEAVER_TEST_MYSQL_URL` / `RBEAVER_TEST_PG_URL`) verifying live connect, metadata, 200-row streaming, cancel, and transactions.

## Acceptance Criteria & Verification

- [x] `cargo test -p rbeaver-driver-mysql -p rbeaver-driver-postgres -p rbeaver-core` passes.
- [x] `cargo check --workspace` passes with 0 errors.
- [x] Dialect DDL tests verify exact SQL output for Add/Modify/Drop Column and Create/Drop Index on both MySQL and PostgreSQL.

---

## Completion Summary

- **Status:** `DONE` (2026-12-28)
- **Toolchain verified:** `rustc 1.100.1` / `cargo 1.100.1` on Windows.

### Files Created / Modified
- **Workspace Manifests:**
  - `Cargo.toml` (activated Phase 02 dependencies: `futures`, `mysql_async`, `tokio-postgres`, `tokio-postgres-rustls`, `rustls`, `webpki-roots`, `russh` with `ring` crypto backend)
  - `crates/rbeaver-core/Cargo.toml`
  - `crates/rbeaver-driver-mysql/Cargo.toml`
  - `crates/rbeaver-driver-postgres/Cargo.toml`
- **`crates/rbeaver-core`:**
  - `src/ssh.rs` (`SshTunnel`: Pure-Rust `russh` client with ephemeral `127.0.0.1:0` TCP listener, `direct-tcpip` forwarding via `tokio::io::copy_bidirectional`, Password + OpenSSH/PEM Private Key auth with optional passphrase loaded via `spawn_blocking`, graceful `close()` + `Drop` cleanup)
  - `src/driver.rs` (added `list_schemas` default method and `table_ddl` method to `DatabaseSession`)
  - `src/schema_diff.rs` (added `RowDmlOp` + `generate_dml_for_engine` for dialect-aware `UPDATE`/`INSERT`/`DELETE` SQL preview)
  - `src/lib.rs` (exported `SshTunnel`, `RowDmlOp`, `generate_dml_for_engine`)
- **`crates/rbeaver-driver-mysql`:**
  - `src/types.rs` (`map_mysql_column_type`, `column_to_meta` capturing `org_name` / `org_table` / `schema` / `PRI_KEY_FLAG`, `mysql_value_to_cell` decoding directly into `ColumnBuffer`)
  - `src/ddl.rs` (`generate_mysql_ddl`, `generate_mysql_dml`)
  - `src/session.rs` (`MySqlDriver`, `MySqlSession` implementing `DatabaseSession` with Pure-Rust `rustls` TLS modes, optional `SshTunnel`, metadata queries, 200-row streaming `execute_query` + `KILL QUERY <connection_id>` cancellation, `SHOW CREATE TABLE`, transactions)
  - `src/lib.rs` (preserved `DRIVER_ID` / `DEFAULT_PORT` constants + exported driver types)
  - `tests/mysql_tests.rs` (unit tests for DDL, DML, type/value mapping + `#[ignore]` live integration test gated by `RBEAVER_TEST_MYSQL_URL`)
- **`crates/rbeaver-driver-postgres`:**
  - `src/tls.rs` (`build_rustls_connector` using `rustls` + `ring` + `webpki-roots` supporting `Disable`/`Prefer`/`Require`/`VerifyCa`/`VerifyFull`)
  - `src/types.rs` (`map_pg_type`, `decode_pg_cell` for all common PG types including arrays, JSON/JSONB, UUID, temporal types, BYTEA, custom fallback, plus Pure-Rust binary `NUMERIC` decoder `decode_pg_numeric_binary`)
  - `src/ddl.rs` (`generate_postgres_ddl`, `generate_postgres_dml`, `reconstruct_create_table_ddl`)
  - `src/session.rs` (`PostgresDriver`, `PostgresSession` implementing `DatabaseSession` with optional `SshTunnel`, catalog metadata queries, `list_schemas`, `query_raw` 200-row streaming with `table_oid`/`column_id` origin & PK resolution, `tokio_postgres::CancelToken` server-side cancellation, manual transaction tracking, DB reconnect on `set_active_database`)
  - `src/lib.rs` (preserved `DRIVER_ID` / `DEFAULT_PORT` constants + exported driver types)
  - `tests/postgres_tests.rs` (unit tests for DDL, DML, type mapping, binary `NUMERIC` decoder, `CREATE TABLE` reconstruction + `#[ignore]` live integration test gated by `RBEAVER_TEST_PG_URL`)

### Key Technical Decisions & API Details
1. **NASM-Free Windows Builds (`ring` Crypto Backend):**
   - `russh = "0.67"` defaults to `aws-lc-rs` which requires NASM on Windows (`aws-lc-sys` build panic). Configuring `russh` with `default-features = false` and `features = ["flate2", "ring", "cipher-aes-cbc", "cipher-aes-ctr", "cipher-aes-gcm", "kex-dh", "kex-ecdh", "key-ecdsa", "key-rsa", "key-encryption", "hash-sha1"]` aligns the entire workspace (`russh`, `mysql_async`, `rustls`) onto Pure-Rust `ring` with zero external native build tools.
2. **Column Origin & Primary Key Preservation:**
   - MySQL captures `org_name`, `org_table`, `schema`, and `PRI_KEY_FLAG` directly from wire column metadata.
   - PostgreSQL resolves `(table_oid, column_id)` from `Statement::columns()` in a single batched `pg_attribute` + `pg_index` query so `ColumnMeta` always carries `original_name`, `source_table`, `source_schema`, `is_primary_key`, and `nullable` for server-side sorting and inline grid editing.
3. **Read-Only Guard & Streaming Invariants:**
   - Both drivers enforce `check_read_only(&request.sql, self.read_only)` before executing any statement and cap row streaming to `request.fetch_limit` (default `200`), populating `has_more`, `execution_time_ms`, and `fetch_time_ms`.

### Verification Results
- `cargo check --workspace` → **PASS** (0 errors, 0 warnings)
- `cargo test -p rbeaver-driver-mysql -p rbeaver-driver-postgres -p rbeaver-core` → **PASS** (19 passed, 0 failed, 2 ignored live tests)
- `cargo test --workspace` → **PASS** (26 passed, 0 failed, 2 ignored live tests)
- `cargo build` → **PASS** (0 errors, 0 warnings)

### Handover Notes for Phase 03
- Instantiate `MySqlDriver::mysql()`, `MySqlDriver::mariadb()`, and `PostgresDriver::new()` in `rbeaver-app` to power the Connection Modal (`Test Connection`, `Connect`) and Lazy Database Navigator.
- Remember that PostgreSQL uses `list_databases()` for top-level databases and `list_schemas(db)` for schemas (`public`, etc.) inside the active database, whereas MySQL/MariaDB treats `list_databases()` directly as schemas for `list_tables(db)`.
- Always dispatch `driver.connect(...)`, `driver.test_connection(...)`, and `session.list_*` calls through `TokioBridge` off the GPUI main thread.
