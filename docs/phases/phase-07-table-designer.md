# Phase 07 — Database Object Viewer & Table Detail Designer

- **Status:** `DONE`
- **Completed:** 2026-12-28
- **Prerequisites:** Phase 06 (`DONE`)
- **Target Scope:** Build the Database/Schema Object Viewer tab (Tables, Views, Indexes, Procedures, Sequences, Triggers, Events, Source) and the Table Detail tab with visual Column/Index creation & editing backed by dialect-specific DDL SQL Preview.

## Deliverables

1. **Database / Schema Object Viewer Tab:**
   - Opened by double-clicking a database/schema in Navigator (or via context menu).
   - Left vertical sub-tabs: `Tables`, `Views`, `Indexes`, `Procedures`, `Sequences` (PG/MariaDB), `Triggers`, `Events` (MySQL), `Source` (schema/DB DDL).
   - `Tables` view displays rich metadata grid: `Table Name`, `Engine` (`InnoDB`), `Auto Increment`, `Rows (est.)`, `Data Size`, `Collation`, `Comment`, with quick filter and double-click to open **Table Detail Tab**.
2. **Table Detail Tab (`Properties` + `Data`):**
   - **`Data` Tab:** Directly embeds the Phase 05–06 Data Grid + Filter Bar + Header Sort + Value Inspector + Inline Edit for `SELECT * FROM <table>`.
   - **`Properties` Tab** with left vertical sub-tabs:
     - **`Columns`:** Lists all columns (Name, Data Type, Length/Precision, Not Null, Default, Auto Increment/Identity, PK, Comment).
       - Actions: **Create Column**, **Edit Column**, **Drop Column** (staged as `SchemaDiffOp`, visually marked pending).
     - **`Indexes`:** Lists all indexes (Name, Columns + Order, Unique, Type: BTREE/HASH/GIN/FULLTEXT, Comment).
       - Actions: **Create Index** modal (name, multi-column picker, ASC/DESC, Unique, Type), **Drop Index** (staged as `SchemaDiffOp`).
     - **`Constraints / Foreign Keys`:** Displays Primary Keys, Unique Constraints, Check Constraints, and Foreign Keys (referenced table/column, ON UPDATE/DELETE rules).
     - **`Triggers`:** Displays table triggers and their definition.
     - **`DDL / Source`:** Displays full `CREATE TABLE ...` DDL with syntax highlighting and Copy button.
3. **Staged DDL & Persist Changes (SQL Preview Dialog):**
   - Bottom toolbar on Table Detail shows `Save` and `Cancel` whenever pending `SchemaDiffOp`s exist.
   - Clicking `Save` runs the dialect DDL generator (`ALTER TABLE ... ADD COLUMN ...`, `ALTER TABLE ... MODIFY COLUMN ...`, `CREATE [UNIQUE] INDEX ...`, `DROP INDEX ...`) and opens the **Persist Changes / SQL Preview Dialog**.
   - Supports **Copy SQL** and **Persist** (executes DDL on server, reports errors clearly if any, and refreshes Table Detail + Navigator metadata).

## Acceptance Criteria & Verification

- [x] `cargo test --workspace` passes (covering MySQL & PostgreSQL DDL generation for Add/Modify/Drop Column and Create/Drop Index).
- [x] Opening a database displays the vertical object tabs (`Tables`, `Views`, `Indexes`, etc.) and table metadata (`Engine`, `Auto Increment`).
- [x] Opening a table allows creating a new column and a new index, inspecting the exact generated `ALTER TABLE` / `CREATE INDEX` SQL in the preview modal, and persisting it successfully on both MySQL/MariaDB and PostgreSQL.

---

## Completion Summary

- **Status:** `DONE` (2026-12-28)
- **Toolchain verified:** `rustc 1.100.1` / `cargo 1.100.1` on Windows.

### Files Created / Modified
- **`crates/rbeaver-core`:**
  - `src/table_designer.rs` (new pure-Rust Table Detail Designer domain module: `RowDiffState`, `EffectiveColumn`, `EffectiveIndex`, `SchemaDiffSummary`, `TableSchemaBuffer` with staging/coalescing for `AddColumn`, `ModifyColumn`, `DropColumn`, `AddIndex`, `DropIndex`, and dialect DDL preview generation; plus `format_bytes`, `split_data_type_and_length`, `combine_data_type_and_length`)
  - `src/metadata.rs` (added `CheckConstraintInfo`)
  - `src/driver.rs` (added default async methods `DatabaseSession::list_database_indexes`, `list_check_constraints`, and `database_ddl`)
  - `src/schema_diff.rs` (enhanced `AddIndex` in `MySqlDdlGenerator` and `PostgresDdlGenerator` to support per-column `ASC`/`DESC` ordering via `format_index_column_spec`, `FULLTEXT`/`SPATIAL`/`HASH` index types, and MySQL index comments)
  - `src/lib.rs` (exported `table_designer` module and `CheckConstraintInfo`)
  - `tests/core_tests.rs` (added `table_schema_buffer_stages_and_generates_mysql_and_postgres_ddl` covering staging, diff projection, MySQL & PostgreSQL DDL generation, and formatting helpers)
- **`crates/rbeaver-driver-mysql`:**
  - `src/session.rs` (implemented `list_database_indexes`, `list_check_constraints` with graceful fallback for MySQL < 8.0.16, and `database_ddl` via `SHOW CREATE DATABASE`)
- **`crates/rbeaver-driver-postgres`:**
  - `src/session.rs` (implemented `list_database_indexes`, `list_check_constraints` via `pg_constraint`, and `database_ddl` via `pg_namespace` + `obj_description`)
- **`crates/rbeaver-app`:**
  - `src/object_viewer.rs` (new `DatabaseObjectViewerPanel` with engine-aware left vertical sub-tabs: `Tables`, `Views`, `Indexes`, `Procedures`, `Sequences`, `Triggers`, `Events`, `Source`, lazy loading per tab, quick filter, rich table metadata grid with `Engine`, `Auto Increment`, `Rows (est.)`, `Data Size`, `Collation`, `Comment`, double-click to open Table Detail, and unit test `object_tabs_match_engine_capabilities`)
  - `src/table_designer.rs` (new `TableDesignerPanel` with top `Properties` / `Data` tabs — `Data` embeds Phase 05–06 `DataGridView` directly; `Properties` provides left vertical sub-tabs `Columns`, `Indexes`, `Constraints / FKs`, `Triggers`, `DDL / Source`, visual `ColumnEditorDialog` and `CreateIndexDialog` with multi-column `ASC`/`DESC` picker & type selector, dirty row indicators, and bottom `Save` / `Cancel` bar)
  - `src/sql_preview_dialog.rs` (added `SqlPreviewDialogView::open_ddl` supporting DDL summary badges, PostgreSQL transactional DDL, and sequential MySQL/MariaDB DDL execution with clear error reporting)
  - `src/state.rs` (added `AppStateEvent::SchemaMetadataChanged` and `notify_schema_metadata_changed`)
  - `src/navigator.rs` (added double-click on Database and Table tree nodes to open Object Viewer / Table Detail, plus live cache refresh on `SchemaMetadataChanged`)
  - `src/shell.rs` (wired `open_object_viewer_tab` to launch `DatabaseObjectViewerPanel` or `TableDesignerPanel`)
  - `src/workspace_panels.rs` (removed obsolete `PlaceholderTabPanel`)
  - `src/main.rs` (declared `mod object_viewer; mod table_designer;`)

### Key Technical Decisions & API Details
1. **Pure-Rust `TableSchemaBuffer` Overlay:**
   - Mirrors Phase 06's `EditBuffer`: stages `SchemaDiffOp`s without mutating server metadata until `Save` → `Persist`, coalesces edits on the same column, cancels no-op edits automatically, and projects `EffectiveColumn`/`EffectiveIndex` with `RowDiffState` (`Unchanged`/`Added`/`Modified`/`Dropped`).
2. **Engine-Aware DDL Persistence (`SqlPreviewDialogView::open_ddl`):**
   - Because MySQL/MariaDB DDL triggers implicit commits, DDL statements execute sequentially on MySQL/MariaDB with clear per-statement error reporting, while PostgreSQL executes DDL atomically inside `execute_transaction`. Read-only connections block both UI staging actions and server execution.
3. **Zero-Duplication `Data` Tab:**
   - Switching to the `Data` tab in `TableDesignerPanel` lazily queries `SELECT * FROM <qualified_table>` (default 200-row limit) and embeds `DataGridView` directly, inheriting Filter Bar, Header Sort, Pagination, Value Inspector, Inline Editing, and Export automatically.

### Verification Results
- `cargo check --workspace` → **PASS** (0 errors, 0 warnings)
- `cargo test --workspace` → **PASS** (52 passed, 0 failed, 2 ignored live DB tests: 15 in `rbeaver-app`, 24 in `rbeaver-core`, 3 in `rbeaver-driver-mysql`, 4 in `rbeaver-driver-postgres`, 6 in `rbeaver-storage`)
- `cargo build` → **PASS** (0 errors, 0 warnings)

### Handover Notes for Phase 08
- `DatabaseSession` metadata methods (`list_databases`, `list_tables`, `list_views`, `list_columns`, `list_foreign_keys`, `list_routines`) and `AppStateEvent::SchemaMetadataChanged` are in place and ready to feed Phase 08's per-connection LRU `MetadataCatalogCache` (`rbeaver-core::catalog_cache`) and SQL Auto-Suggestion / IntelliSense engine (`rbeaver-core::completion`).
- Remember to keep `rbeaver-core::completion` 100% pure-Rust and GUI-independent so all clause-context, forward-alias, scoring, and smart-case rules are unit-testable in `cargo test --workspace`.
