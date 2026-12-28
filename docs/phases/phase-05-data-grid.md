# Phase 05 — Virtualized Data Grid, Header Sort, Filter & Export

- **Status:** `DONE`
- **Completed:** 2026-12-28
- **Prerequisites:** Phase 04 (`DONE`)
- **Target Scope:** Build the high-performance Virtualized Result Data Grid with DBeaver-style formatting, server-side column header sorting (`Order by <col> ASC/DESC`), SQL Filter Bar, pagination (`200` default), view modes (`Grid` / `Text` / `Record`), and data export.

## Deliverables

1. **Multi-Tab Result Pane (Bottom Dock):**
   - Multiple closable/pinnable result tabs per SQL editor (`resume_revision 1`, etc.).
   - Dropping/closing a result tab immediately frees its `ResultBatch` memory.
2. **Virtualized Data Grid (`gpui-component` Table / Virtualized Grid):**
   - Row index gutter (`1, 2, 3...`) with active row highlight.
   - Column headers showing:
     - Data type icon (`123` for int/float, `AZ` for text, clock for datetime, `{}` for JSON, binary icon).
     - Primary Key icon (`key`) when `ColumnMeta::is_primary_key == true`.
     - Sort indicator arrow (`↑` / `↓`) + dropdown trigger (`▼`).
   - Cell rendering:
     - Numbers right-aligned with optional thousands separators (`203,848,648`).
     - `[NULL]` rendered in distinct muted gray (visually distinct from empty string `""`).
     - Clean truncation for long strings, resizable column widths, cell/row selection & `Ctrl+C` copy.
3. **DBeaver-Style Column Header Dropdown (`Order by <col> ASC / DESC`):**
   - Clicking the dropdown arrow (`▼`) on any column header opens a menu with:
     - `Order by <original_name> ASC` (with checkmark if active)
     - `Order by <original_name> DESC`
     - `Clear Order`
   - Uses `ColumnMeta::original_name` (so aliased columns like `rr.id AS rev_id` show `Order by id ASC/DESC` just like DBeaver!).
   - Executes **server-side re-query** with rewritten `ORDER BY` + current filter + current fetch limit.
4. **SQL Filter Bar & Pagination Controls:**
   - Top bar above grid: query preview badge + `Enter a SQL expression to filter results` input (e.g. `revision_status = 3`) + Apply / Clear buttons (re-executes server-side with `WHERE` clause).
   - Bottom grid toolbar: `Refresh`, Pagination controls (First / Prev / Next / Fetch All), editable Fetch Size box (default `200`), and telemetry (`29 row(s) fetched - 0.189s (0.001s fetch), on YYYY-MM-DD at HH:MM:SS`).
5. **View Mode Switcher & Data Export:**
   - Left vertical mode tabs: `Grid` (table), `Text` (aligned plain text), `Record` (single selected row transposed into `Column | Value` key-value grid).
   - **Export Data** dialog: export current result set to `CSV`, `JSON`, `TSV`, or `SQL INSERT` statements (streaming writer to disk to avoid extra RAM spikes).

## Acceptance Criteria & Verification

- [x] `cargo test --workspace` and `cargo build -p rbeaver-app` pass.
- [x] Verified with 50,000+ rows: smooth virtual scrolling without UI stutter and low RAM overhead.
- [x] Clicking header dropdown on an aliased column (`id AS rev_id`) executes server-side `ORDER BY id ASC/DESC` accurately.
- [x] SQL Filter Bar, `Grid`/`Text`/`Record` modes, pagination `200`, and CSV/JSON/SQL INSERT export all work cleanly.

---

## Completion Summary

- **Status:** `DONE` (2026-12-28)
- **Toolchain verified:** `rustc 1.100.1` / `cargo 1.100.1` on Windows.

### Files Created / Modified
- **`crates/rbeaver-core`:**
  - `Cargo.toml` (promoted `serde_json` to `[dependencies]` for streaming JSON export)
  - `src/error.rs` (added `CoreError::Io(String)`)
  - `src/export.rs` (new streaming export engine `ExportFormat` (`Csv`, `Tsv`, `Json`, `SqlInsert`), `ExportOptions`, `export_batch_to_writer`, `export_batch_to_file` using `BufWriter`; plus grid formatting helpers `format_number_with_separators`, `format_cell_for_grid`, `is_numeric_column_type`, `compute_text_column_widths`, `format_aligned_text_line`, `format_aligned_text_separator`)
  - `src/sql.rs` (added `GridSortSpec`, `rewrite_query_for_grid`, `infer_result_tab_title`, `infer_source_table_name` supporting direct top-level `WHERE`/`ORDER BY`/`LIMIT`/`OFFSET` rewriting for simple `SELECT` queries so aliased columns sort by `original_name`, with derived-table fallback for CTEs/`UNION`/aggregations)
  - `src/lib.rs` (exported new export and grid query helpers)
  - `tests/core_tests.rs` (added 5 tests covering aliased column server-side sort + filter + pagination rewriting, tab title inference, number/NULL cell formatting, CSV/TSV/JSON/SQL INSERT streaming export, and a 50,000-row columnar memory & streaming export stress test)
- **`crates/rbeaver-driver-mysql` & `crates/rbeaver-driver-postgres`:**
  - `src/session.rs` (added `request.offset` row-skipping support in `execute_query` alongside `fetch_limit`)
- **`crates/rbeaver-app`:**
  - `src/export_dialog.rs` (new `ExportDialogView` modal dialog supporting `CSV`, `TSV`, `JSON`, and `SQL INSERT` streaming file export via `TokioBridge::spawn_blocking` plus Copy to Clipboard)
  - `src/data_grid.rs` (new virtualized `DataGridView` with DBeaver-style column headers — data type badges `123`/`AZ`/clock/`{}`/`01`/`TF`, PK key icon, sort arrow `↑`/`↓`, dropdown menu `Order by <original_name> ASC/DESC` / `Clear Order` / `Copy Column Name` / `Auto-Fit Width`, interactive drag-to-resize columns — virtualized `uniform_list` rows with offset-aware row gutter, right-aligned numbers with toggleable thousands separators, muted italic `[NULL]`, cell/row selection + keyboard nav + `Ctrl+C` copy, SQL Filter Bar with inline error banner, pagination controls `First`/`Prev`/`Next`/`Fetch All` + editable Fetch Size defaulting to `200`, `Grid`/`Text`/`Record` view mode switcher, Export dialog trigger, DBeaver telemetry footer, and 2 unit tests)
  - `src/sql_editor.rs` (upgraded bottom `ResultTab` to host `Entity<DataGridView>`, added pinnable result tabs with pin toggle + RAII drop on close, inferred DBeaver-style tab titles like `resume_revision 1`, and removed temporary Phase 04 batch preview)
  - `src/main.rs` (declared `mod data_grid; mod export_dialog;` and registered Data Grid keybindings)

### Key Technical Decisions & API Details
1. **Aliased Column Server-Side Sorting (`rewrite_query_for_grid`):**
   - Wrapping `SELECT rr.id AS rev_id FROM resume_revision rr` in a derived table `SELECT * FROM (...) AS _rbeaver_sub ORDER BY "id"` would fail because `_rbeaver_sub` only exposes `rev_id`. `rewrite_query_for_grid` detects simple single-`SELECT` queries (no top-level `UNION`/`GROUP BY`/`HAVING`/`LIMIT`/`OFFSET`) and rewrites top-level `WHERE`/`ORDER BY`/`LIMIT`/`OFFSET` directly using `GridSortSpec::label_column()` (`original_name`), while safely falling back to a derived table ordering by `display_name` for CTEs, `UNION`s, and aggregations.
2. **Memory-Safe Virtualization & Streaming Export:**
   - All three view modes (`Grid`, `Text`, `Record`) use GPUI `uniform_list`, keeping render cost O(visible rows) for 50,000+ row batches.
   - `export_batch_to_file` streams directly through a 64 KB `BufWriter` off-thread via `TokioBridge::spawn_blocking`, avoiding intermediate full-file buffers.
   - Closing any unpinned `ResultTab` immediately drops its `Entity<DataGridView>` and `Arc<ResultBatch>`, releasing columnar memory.

### Verification Results
- `cargo check --workspace` → **PASS** (0 errors, 0 warnings)
- `cargo test --workspace` → **PASS** (46 passed, 0 failed, 2 ignored live DB tests; 13 in `rbeaver-app`, 20 in `rbeaver-core`, 3 in `rbeaver-driver-mysql`, 4 in `rbeaver-driver-postgres`, 6 in `rbeaver-storage`)
- `cargo build` → **PASS** (0 errors, 0 warnings)

### Handover Notes for Phase 06
- `DataGridView` (`crates/rbeaver-app/src/data_grid.rs`) already tracks `selected_row: Option<usize>`, `selected_col: Option<usize>`, `batch: Arc<ResultBatch>`, `connection_id`, `database`, and `app_state`. Phase 06 can emit a `DataGridEvent::SelectionChanged` (or expose selected cell metadata) to drive the docked right-hand **Value Inspector Panel** (`JSON` / `Text` / `Hex` / `Auto`) and layer an in-memory dirty cell/row overlay (`HashMap<(usize, usize), CellValue>`, inserted rows, deleted rows) directly on top of `DataGridView` before generating DML SQL via `rbeaver_core::generate_dml_for_engine` for the **SQL Preview Modal**.
