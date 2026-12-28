# Phase 04 — Multi-Tab SQL Editor & Query Execution

- **Status:** `DONE`
- **Completed:** 2026-12-28
- **Prerequisites:** Phase 03 (`DONE`)
- **Target Scope:** Implement the multi-tab SQL Script Editor with Tree-sitter SQL syntax highlighting, DBeaver-style vertical action bar, async query execution via Tokio bridge, query cancellation, and query history.

## Deliverables

1. **Multi-Tab SQL Workspace:**
   - Tab bar showing DB engine icon + `<connection-name> Script-N` (matching DBeaver's `<cluster-main-prod-ro...> Script-148`).
   - Support opening multiple script tabs bound to different connections/databases simultaneously.
   - Auto-save unsaved script contents periodically into `rbeaver-storage` (`saved_scripts`) so tabs survive restart.
2. **SQL Code Editor (`gpui-component` Rope Editor + `tree-sitter-sql`):**
   - Monospace code editor with line numbers, dark theme SQL highlighting (keywords, comments, identifiers, strings, numbers), bracket matching, and smooth scrolling.
   - Selection-aware & cursor-aware execution using `rbeaver-core::sql` statement splitter:
     - `Ctrl+Enter`: Execute selected SQL, or the single SQL statement under cursor.
     - `Alt+X`: Execute entire script sequentially.
     - `Ctrl+Shift+Enter`: Execute in a new Result Tab.
3. **Left Vertical Editor Mini-Toolbar (DBeaver layout):**
   - Execute Statement (Play), Execute Script (Play-all), Execute in New Tab, **Stop / Cancel Running Query** (active while running), Format SQL (basic SQL formatter), Query History drawer toggle.
4. **Non-Blocking Execution Pipeline & Telemetry:**
   - Dispatches queries through `TokioBridge` with `CancellationToken`.
   - Live running indicator & elapsed timer per tab while waiting for DB response.
   - Emits `ResultBatch` (or execution summary for non-SELECT statements / rich error banner with line/position highlight) to the bottom result pane.
   - Logs every executed query (SQL, connection, DB, duration, row count, status) to `query_history` in `rbeaver-storage`.

## Acceptance Criteria & Verification

- [x] `cargo test --workspace` and `cargo build -p rbeaver-app` pass.
- [x] Can open multiple SQL tabs across MySQL & Postgres connections, run single statements (`Ctrl+Enter`) and multi-statement scripts (`Alt+X`), cancel a slow query (`SELECT SLEEP(10)` / `pg_sleep(10)`), and view Query History.
- [x] UI remains responsive (no frame drops) while a query executes.

---

## Completion Summary

- **Status:** `DONE` (2026-12-28)
- **Toolchain verified:** `rustc 1.100.1` / `cargo 1.100.1` on Windows.

### Files Created / Modified
- **`crates/rbeaver-core`:**
  - `src/sql.rs` (added string/comment-safe `format_sql`, `SqlErrorLocation`, `extract_error_location` for MySQL/MariaDB & PostgreSQL error line/position parsing, and 3 unit tests)
  - `src/lib.rs` (re-exported `SqlErrorLocation`, `extract_error_location`, `format_sql`)
- **`crates/rbeaver-app`:**
  - `Cargo.toml` (added workspace dep `tokio-util` for `CancellationToken`)
  - `src/sql_editor.rs` (new `SqlEditorPanel` implementing `BasePanel` + `Panel` + `Focusable`: DBeaver-style tab header `<connection-name> Script-N` with engine icon & env accent, per-tab connection/database dropdown bar, `Editor` + `EditorState` with `.language("sql")` (`tree-sitter-sql`) & line numbers, debounced auto-save to `LocalStore::save_script`, left vertical action bar — Execute Statement / Execute Script / Execute in New Result Tab / Cancel / Format SQL / Query History toggle — non-blocking `TokioBridge` execution with `CancellationToken`, live 100ms elapsed timer & `Spinner`, read-only enforcement via `check_read_only`, error banner + `EditorState` `Diagnostic` line/column highlight & Jump-to-Error, multi-result bottom tabs inside `v_resizable` with virtualized `uniform_list` preview & immediate RAII drop on close, collapsible Query History drawer with search/scope/clear backed by `LocalStore`, keybindings via `register_keybindings`, and 4 unit tests)
  - `src/main.rs` (declared `mod sql_editor;` and registered SQL editor keybindings on startup)
  - `src/shell.rs` (replaced `PlaceholderTabPanel` for SQL Editor tabs with `SqlEditorPanel::new_script` and added startup off-thread restoration of up to 12 non-empty `saved_scripts` drafts from `LocalStore::list_scripts`)
  - `src/workspace_panels.rs` (removed now-unused `PlaceholderTabKind::SqlEditor` variant to keep zero warnings)

### Key Technical Decisions & API Details
1. **Shortcut Handling with `gpui-base` 1.1.0 `EditorState`:**
   - `gpui-base` natively binds `ctrl-enter` / `cmd-enter` to `Enter { secondary: true, shift: false }` and emits `InputEvent::PressEnter { secondary: true, shift: false }` without inserting a newline. `SqlEditorPanel` subscribes to `InputEvent::PressEnter { secondary: true, shift }` for `Ctrl+Enter`, and binds custom actions on key context `"SqlEditor"` for `ctrl-shift-enter` (`ExecuteInNewTab`), `alt-x` (`ExecuteScript`), `ctrl-shift-f` (`FormatSql`), and `ctrl-.` (`CancelQuery`).
2. **Rust 2024 `impl Trait` Lifetime Capture & `ElementId` Keys:**
   - Helper methods returning `impl IntoElement` that are stored in a local variable before further `cx` borrows need `+ use<>` under Rust 2024 edition.
   - `ElementId` does not implement `From<(&str, Uuid)>`; `uuid_key(id)` converts UUIDs to `u64` for tuple element IDs.
3. **Zero UI Thread Blocking & Memory Safety:**
   - All query execution, cancellation, `saved_scripts` auto-save/restoration, and `query_history` reads/writes run off-thread via `TokioBridge::spawn` / `TokioBridge::spawn_blocking`.
   - Closing any bottom `ResultTab` immediately removes and drops its `Arc<ResultBatch>`, releasing columnar memory right away.

### Verification Results
- `cargo check --workspace` → **PASS** (0 errors, 0 warnings)
- `cargo test --workspace` → **PASS** (39 passed, 0 failed, 2 ignored live DB tests; 11 in `rbeaver-app`, 15 in `rbeaver-core`, 3 in `rbeaver-driver-mysql`, 4 in `rbeaver-driver-postgres`, 6 in `rbeaver-storage`)
- `cargo build` → **PASS** (0 errors, 0 warnings)

### Handover Notes for Phase 05
- `SqlEditorPanel::render_batch_preview(...)` in `crates/rbeaver-app/src/sql_editor.rs` currently renders a lightweight virtualized `uniform_list` preview of `Arc<ResultBatch>` inside each `ResultTab`. Phase 05 should replace that preview with a dedicated virtualized `DataGrid` view (`gpui-component` `Table` / `TableDelegate` or custom virtualized grid) supporting server-side column header sorting (`rewrite_query_with_filter_and_sort`), SQL Filter Bar (`WHERE`), pagination (`Fetch Next 200` / `Fetch All`), copy cell/row, and CSV/JSON/SQL export.
- Each `ResultTab` already stores `executed_sql: String`, `elapsed_ms: u64`, and `outcome: ResultTabOutcome::Batch(Arc<ResultBatch>)`, making it straightforward to re-run filtered/sorted queries against the tab's bound `connection_id` and `database`.
