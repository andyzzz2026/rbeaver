# Phase 01 — Core Domain, Columnar Buffer & Local Storage

- **Status:** `DONE`
- **Completed:** 2026-12-28
- **Prerequisites:** Phase 00 (`DONE`)
- **Target Scope:** Build the foundational pure-Rust core types, memory-optimized columnar result storage, SQL utilities, and persistent local storage (SQLite + OS Keyring) with comprehensive unit tests.

## Deliverables

1. **`crates/rbeaver-core`:**
   - `config.rs`: `EngineKind` (`MySql`, `MariaDb`, `PostgreSql`), `EnvironmentTag` (`Local`, `Dev`, `Staging`, `Production`), `TlsMode`, `SshAuthMethod`, `SshTunnelConfig`, `ConnectionConfig` (serializable, **no plaintext passwords**), `ConnectionSecrets` (runtime-only secret struct).
   - `result.rs`: `ColumnType`, `ColumnMeta` (including `name`, `original_name`, `source_table`, `source_schema`, `is_primary_key`, `nullable`), `ColumnBuffer` (columnar storage using `i64`, `f64`, `bool`, `CompactString`, `Bytes`), `CellValue` view/edit enum, `ResultBatch` with `row_count`, `has_more`, `execution_time_ms`, `fetch_time_ms`, and helper methods (`get_cell`, `format_cell`, `estimated_memory_bytes`).
   - `metadata.rs`: Structs for `DatabaseInfo`, `TableInfo` (with `engine`, `auto_increment`, `row_estimate`, `data_length`, `collation`, `comment`), `ViewInfo`, `IndexInfo`, `ColumnDefinition`, `ForeignKeyInfo`, `TriggerInfo`, `RoutineInfo`, `SequenceInfo`, `EventInfo`.
   - `schema_diff.rs`: `SchemaDiffOp` enum (`AddColumn`, `ModifyColumn`, `DropColumn`, `AddIndex`, `DropIndex`) + dialect-aware DDL SQL generator stubs/traits.
   - `driver.rs`: `DatabaseDriver` and `DatabaseSession` async traits covering metadata listing, streaming `execute_query` with `fetch_limit` & `CancellationToken`, `set_active_database`, transactions (`set_auto_commit`, `commit`, `rollback`), `generate_ddl`, `ping`, `close`.
   - `sql.rs`:
     - SQL statement splitter (handles `;` inside single/double/backtick/dollar-quoted strings and `--` / `/* */` comments; returns statement spans so the editor can execute the statement at cursor).
     - Read-Only SQL guard (detects mutating statements: `INSERT`, `UPDATE`, `DELETE`, `REPLACE`, `DROP`, `ALTER`, `TRUNCATE`, `CREATE`, `GRANT`, `REVOKE`).
     - Server-side `ORDER BY` & `WHERE` filter query wrapper/rewriter helper.
2. **`crates/rbeaver-storage`:**
   - SQLite database initialization in user app-data dir (`directories` crate, plus injectable path / `:memory:` for tests).
   - Migrations/tables: `connections`, `query_history`, `saved_scripts`.
   - CRUD API for connections, query history, and script drafts.
   - `SecretStore` trait with `KeyringSecretStore` (Windows Credential Manager / macOS Keychain / Linux Secret Service via `keyring`) + `InMemorySecretStore` for unit tests.

## Acceptance Criteria & Verification

- [x] `cargo test -p rbeaver-core -p rbeaver-storage` passes 100%.
- [x] Unit tests cover: SQL splitter edge cases (quotes, comments, cursor position), Read-Only guard, `ColumnBuffer` formatting/NULL handling/UTF-8, SQLite connection + history CRUD, secret store roundtrip.
- [x] `cargo check --workspace` passes with 0 warnings/errors.

---

## Completion Summary

- **Status:** `DONE` (2026-12-28)
- **Toolchain verified:** `rustc 1.100.1` / `cargo 1.100.1` on Windows.

### Files Created / Modified
- **Workspace Manifests:**
  - `Cargo.toml` (activated Phase 01 workspace dependencies: `tokio-util`, `async-trait`, `thiserror`, `serde`, `serde_json`, `compact_str`, `bytes`, `uuid`, `chrono`, `rusqlite`, `keyring` with `windows-native` / `apple-native` / `sync-secret-service`, `directories`)
  - `crates/rbeaver-core/Cargo.toml`
  - `crates/rbeaver-storage/Cargo.toml`
- **`crates/rbeaver-core`:**
  - `src/error.rs` (`CoreError`, `CoreResult`)
  - `src/config.rs` (`EngineKind`, `EnvironmentTag`, `TlsMode`, `SshAuthMethod`, `SshTunnelConfig`, `ConnectionConfig`, `ConnectionSecrets` with redacted `Debug`)
  - `src/result.rs` (`ColumnType`, `ColumnMeta`, `CellValue` with display & dialect SQL literal formatting, `ColumnBuffer`, `ResultBatch` with `estimated_memory_bytes`)
  - `src/metadata.rs` (`DatabaseInfo`, `TableInfo`, `ViewInfo`, `ColumnDefinition`, `IndexInfo`, `ForeignKeyInfo`, `TriggerInfo`, `RoutineKind`, `RoutineInfo`, `SequenceInfo`, `EventInfo`)
  - `src/schema_diff.rs` (`SchemaDiffOp`, `DdlGenerator`, `MySqlDdlGenerator`, `PostgresDdlGenerator`, `generate_ddl_for_engine`)
  - `src/driver.rs` (`QueryRequest` defaulting to `DEFAULT_FETCH_LIMIT = 200`, `DatabaseDriver`, `DatabaseSession`)
  - `src/sql.rs` (`SqlStatementSpan`, `split_statements`, `statement_at_cursor`, `is_mutating_statement`, `check_read_only`, `SortDirection`, `SortClause`, `rewrite_query_with_filter_and_sort`)
  - `src/lib.rs` (re-exports)
  - `tests/core_tests.rs` (11 integration tests)
- **`crates/rbeaver-storage`:**
  - `src/error.rs` (`StorageError`, `StorageResult`)
  - `src/models.rs` (`QueryHistoryEntry`, `SavedScript`)
  - `src/db.rs` (`LocalStore` with WAL mode, schema migrations v1, and CRUD for `connections`, `query_history`, `saved_scripts`; `default_db_path` via `directories`)
  - `src/secrets.rs` (`SecretStore` trait, `KeyringSecretStore`, `InMemorySecretStore`)
  - `src/lib.rs` (re-exports)
  - `tests/storage_tests.rs` (6 integration tests including Windows Credential Manager roundtrip)

### Key Technical Decisions & API Details
1. **Security & Zero Plaintext Secrets:**
   - `ConnectionConfig` contains no password or passphrase fields and is stored as JSON in SQLite.
   - `ConnectionSecrets` intentionally does not implement `Serialize`/`Deserialize` and redacts all values in `Debug` (`"[REDACTED]"`).
   - `keyring = "3"` is configured with `features = ["windows-native", "apple-native", "sync-secret-service"]` so Windows Credential Manager works out of the box (verified by `os_keyring_secret_store_roundtrip`) while remaining cross-platform.
2. **Columnar Storage & Memory Tracking:**
   - `ColumnBuffer` stores columns in typed vectors (`Bool`, `Int`, `Float`, `Text(CompactString)`, `Bytes`) with `estimated_memory_bytes()` accounting for vector capacity and heap allocations (ignoring inline `CompactString` buffers).
   - `CellValue::to_sql_literal(EngineKind)` is already available for Phase 06 inline grid editing SQL Preview.
3. **SQL Utilities:**
   - `split_statements` handles `'...'`, `"..."`, `` `...` ``, PostgreSQL `$tag$...$tag$`, `--`, `#`, and nested `/* ... */` comments, returning exact byte spans (`SqlStatementSpan`).
   - `is_mutating_statement` / `check_read_only` skips leading comments and also inspects CTEs (`WITH ... DELETE/UPDATE/INSERT`) to prevent read-only bypasses.
   - `rewrite_query_with_filter_and_sort` wraps base queries in `SELECT * FROM (...) AS _rbeaver_sub` with dialect-quoted `ORDER BY`.

### Verification Results
- `cargo test -p rbeaver-core -p rbeaver-storage` → **PASS** (17/17 tests passed: 11 in `rbeaver-core`, 6 in `rbeaver-storage`, 0 warnings)
- `cargo check --workspace` → **PASS** (0 errors, 0 warnings)
- `cargo test --workspace` → **PASS** (20/20 tests passed across all 5 crates)
- `cargo build` → **PASS** (0 errors, 0 warnings)

### Handover Notes for Phase 02
- Uncomment the Phase 02 workspace dependencies in root `Cargo.toml` (`futures`, `anyhow`, `mysql_async`, `tokio-postgres`, `tokio-postgres-rustls`, `rustls`, `webpki-roots`, `russh`) as needed by `rbeaver-core` (for SSH tunnel), `rbeaver-driver-mysql`, and `rbeaver-driver-postgres`.
- Implement `DatabaseDriver` and `DatabaseSession` from `rbeaver_core::driver` in both driver crates, honoring `request.fetch_limit` (default 200), `CancellationToken`, and `check_read_only(&request.sql, config.read_only)` before executing queries.
- Use `ColumnBuffer` / `ResultBatch::new` to stream rows directly into columnar buffers rather than intermediate `Vec<Vec<String>>`.
