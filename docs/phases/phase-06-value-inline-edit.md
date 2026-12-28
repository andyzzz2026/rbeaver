# Phase 06 — Value Inspector Panel & Inline Grid Editing (+ SQL Preview)

- **Status:** `DONE`
- **Completed:** 2026-12-28
- **Prerequisites:** Phase 05 (`DONE`)
- **Target Scope:** Implement the collapsible right-side Value Inspector panel and full DBeaver-style inline Grid Editing (edit cell, add/duplicate/delete row, stage dirty changes, preview generated SQL, Save/Cancel).

## Deliverables

1. **Value Inspector Side Panel (Collapsible Right Dock next to Result Grid):**
   - Automatically tracks the currently selected cell in the Data Grid.
   - Resizable splitter handle matching DBeaver's layout.
   - Viewer/Formatter mode switcher:
     - `Text` (wrapped full string, ideal for long paths like `cv_file` or long text columns)
     - `JSON` (auto-detected or manual switch: pretty-printed + syntax highlighted + valid/invalid badge)
     - `Hex` (for binary/`BYTEA`/`BLOB` values)
   - Quick actions: `Copy Value`, `Set NULL`, and direct text editing synced back into the grid's staged edit state.
2. **Inline Grid Editing & Change Staging (`EditBuffer`):**
   - Double-click a cell in the Grid (or edit via Value Panel) to modify its value; support setting a cell explicitly to `NULL`.
   - Grid bottom toolbar actions: `Add Row (+)` , `Duplicate Row`, `Delete Row (-)`, `Save`, `Cancel`.
   - Visual dirty state: modified cells highlighted in amber/blue, inserted rows tinted green, deleted rows struck-through/red.
   - `Cancel` discards all staged changes immediately without touching the database.
3. **Editability & Primary Key Safety Checks:**
   - Editing enabled only when:
     - Connection is NOT `read_only`.
     - Result set maps to a single base table with identifiable Primary Key (or Unique Key) columns in `ColumnMeta`.
   - Otherwise, grid stays read-only with a clear tooltip explaining why (e.g. "Read-only connection" or "No Primary Key found for result set").
4. **Save with SQL Preview Dialog (Persist Changes):**
   - Clicking `Save` invokes the dialect DML generator (`rbeaver-driver-mysql` / `rbeaver-driver-postgres`) to produce exact `UPDATE`, `INSERT`, and `DELETE` statements keyed by PK.
   - Opens **SQL Preview Modal** displaying all generated statements with SQL syntax highlighting, `Copy SQL`, `Cancel`, and `Persist` buttons.
   - Clicking `Persist` executes all statements atomically inside a transaction, clears dirty state, and updates/refreshes affected rows.

## Acceptance Criteria & Verification

- [x] `cargo test --workspace` passes (including unit tests for `EditBuffer` diffing & DML generation for MySQL and PostgreSQL).
- [x] Selecting a long string or JSON cell shows full content in Value Inspector; editing in either Grid or Value Inspector marks cell dirty.
- [x] Clicking `Save` shows accurate `UPDATE ... WHERE <pk> = ...` SQL preview; clicking `Persist` updates the DB and `Cancel` cleanly reverts.
- [x] Read-only connections strictly block inline edits.

---

## Completion Summary

- **Status:** `DONE` (2026-12-28)
- **Toolchain verified:** `rustc 1.100.1` / `cargo 1.100.1` on Windows.

### Files Created / Modified
- **`crates/rbeaver-core`:**
  - `src/edit_buffer.rs` (new pure-Rust inline editing domain module: `GridEditability`, `EditableTarget`, `ReadOnlyReason`, `check_grid_editability`, `DisplayRowRef`, `EditSummary`, `EditBuffer` with smart diffing, add/duplicate/delete row staging, deterministic PK-keyed `to_dml_ops` and `generate_preview_sql`; plus `parse_cell_input`, `parse_hex_bytes`, `format_cell_value_for_grid`, `format_hex_dump`, `looks_like_json`, `try_pretty_json`)
  - `src/driver.rs` (added default async method `DatabaseSession::execute_transaction` running DML/DDL atomically inside `BEGIN`/`START TRANSACTION`...`COMMIT` with automatic `ROLLBACK` on error, or `SAVEPOINT`/`RELEASE SAVEPOINT`/`ROLLBACK TO SAVEPOINT` when already inside a manual transaction)
  - `src/lib.rs` (exported `edit_buffer` module and public symbols)
  - `tests/core_tests.rs` (added 3 unit tests covering `check_grid_editability` read-only/single-table/PK guards, `EditBuffer` diffing/revert/insert/duplicate/delete + MySQL & PostgreSQL DML generation, and JSON/hex/primitive parsers & formatters)
- **`crates/rbeaver-app`:**
  - `src/value_inspector.rs` (new collapsible right-side `ValueInspectorView` tracking selected cells across Grid & Record modes, with `Auto` / `Text` / `JSON` (syntax-highlighted `EditorState::language("json")` + `Valid JSON`/`Invalid JSON` badge + `Pretty` format button) / `Hex` (16-byte offset + ASCII dump) modes, `Copy Value`, `Set NULL`, live-synced editing back to `DataGridView`'s `EditBuffer`, and 1 unit test)
  - `src/sql_preview_dialog.rs` (new `SqlPreviewDialogView` modal showing `UPDATE`/`INSERT`/`DELETE` summary badges, syntax-highlighted SQL preview editor, `Copy SQL`, `Cancel`, and transactional `Persist` executing off-thread via `TokioBridge` with automatic rollback error reporting)
  - `src/data_grid.rs` (integrated `EditBuffer` overlay, double-click / `F2` inline cell editor with `Enter` commit & `Escape` cancel, visual dirty cell/row styling — amber modified cells, green inserted `+` rows, red struck-through deleted `-` rows — bottom toolbar actions `Add Row (+)`, `Duplicate Row`, `Delete Row (-)`, `NULL`, `Save (N)`, `Cancel`, read-only lock badge with explanatory tooltip, `Value` panel toggle, and resizable 5px drag splitter for `ValueInspectorView`; wired `Save` to `rbeaver_driver_mysql::generate_mysql_dml` / `rbeaver_driver_postgres::generate_postgres_dml` and `SqlPreviewDialogView`)
  - `src/main.rs` (declared `mod sql_preview_dialog; mod value_inspector;`)

### Key Technical Decisions & API Details
1. **Immutable `ResultBatch` + Pure-Rust `EditBuffer` Overlay:**
   - Rather than mutating columnar `ColumnBuffer` vectors in place, `EditBuffer` layers `modified_cells: BTreeMap<(usize, usize), CellValue>`, `deleted_rows: BTreeSet<usize>`, and `inserted_rows: Vec<Vec<CellValue>>` over `Arc<ResultBatch>`. Reverting a cell to its original value automatically clears its dirty state, and `Cancel` discards all changes in O(1) without re-querying.
2. **Primary Key & Read-Only Safety (`check_grid_editability`):**
   - Inline editing is enabled strictly when `read_only == false`, all columns with a `source_table` map to a single base table, and at least one column has `is_primary_key == true`. Generated `UPDATE`/`DELETE` statements always key `WHERE` on the **original** PK values using `ColumnMeta::effective_column_name()` (`original_name`), and `INSERT` omits `NULL` PK columns so `AUTO_INCREMENT`/`SERIAL` defaults work cleanly.
3. **Atomic Transaction Persistence (`DatabaseSession::execute_transaction`):**
   - `SqlPreviewDialogView` re-checks `check_read_only` before dispatching to `TokioBridge` and runs all statements atomically (`BEGIN`/`START TRANSACTION` + `COMMIT`/`ROLLBACK` in auto-commit mode, or `SAVEPOINT rbeaver_grid_persist` when in manual transaction mode), then clears `EditBuffer` and refreshes the grid on commit.

### Verification Results
- `cargo check --workspace` → **PASS** (0 errors, 0 warnings)
- `cargo test --workspace` → **PASS** (50 passed, 0 failed, 2 ignored live DB tests; 14 in `rbeaver-app`, 23 in `rbeaver-core`, 3 in `rbeaver-driver-mysql`, 4 in `rbeaver-driver-postgres`, 6 in `rbeaver-storage`)
- `cargo build` → **PASS** (0 errors, 0 warnings)

### Handover Notes for Phase 07
- `SqlPreviewDialogView` (`crates/rbeaver-app/src/sql_preview_dialog.rs`) and `DatabaseSession::execute_transaction` (`crates/rbeaver-core/src/driver.rs`) are ready to be reused or mirrored for the Table Detail Designer's `ALTER TABLE` / `CREATE INDEX` **DDL SQL Preview** flow in Phase 07.
- `AppStateEvent::OpenObjectViewer { connection_id, database, object_name }` is already wired in `crates/rbeaver-app/src/state.rs` and `navigator.rs`; Phase 07 can replace the placeholder `ObjectViewerPanel` in `workspace_panels.rs` with the full Database Object Viewer (`Tables` / `Views` / `Triggers` / `Routines` / `Sequences` / `Events`) and Table Detail Designer (`Properties` / `Data` / `ER Diagram` / `DDL`, plus `Columns`, `Indexes`, `Foreign Keys`, `Triggers` sub-tabs).
