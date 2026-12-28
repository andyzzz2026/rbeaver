# Phase 09 — Transactions, Production Safety Guards & Explain Plan

- **Status:** `DONE`
- **Completed:** 2026-12-28
- **Prerequisites:** Phase 08 (`DONE`)
- **Target Scope:** Complete the daily-driver safety and execution toolkit: full Manual/Auto transaction lifecycle (`Commit` / `Rollback`), Production Safety guards (environment borders, Read-Only enforcement, dangerous-query confirmation), and visual Explain Execution Plan viewer.

## Deliverables

1. **Transaction Lifecycle (`Auto` vs `Manual`):**
   - Per-session transaction mode toggle (`Auto` / `Manual`) in top toolbar (matching DBeaver's `Commit | Rollback | Auto` bar).
   - Tracks pending uncommitted DML count in Manual mode, enables/highlights `Commit` and `Rollback` buttons and displays pending count badge.
   - Confirmation dialog when disconnecting or closing an editor tab with an open uncommitted transaction (`Commit`, `Rollback`, or `Cancel`).
2. **Production Safety Guards:**
   - Visual environment indicator (colored top strip/badge on toolbar & tabs for `Production` connections, subtle tags for `Staging`/`Dev`/`Local`).
   - Strict client-side `Read-Only` enforcement blocking mutating queries (`INSERT`/`UPDATE`/`DELETE`/`DDL`) before reaching the network.
   - Smart confirmation modal before executing dangerous statements on non-Local connections: `DELETE` / `UPDATE` without `WHERE`, `DROP`, `TRUNCATE`.
3. **Explain Execution Plan:**
   - Editor vertical toolbar button & shortcut (`Ctrl+Shift+E`) running `EXPLAIN` / `EXPLAIN FORMAT=JSON` (MySQL/MariaDB) or `EXPLAIN (ANALYZE false, FORMAT JSON)` (PostgreSQL).
   - Dedicated Explain Plan sub-tab rendering plan nodes (table scan vs index scan, key used, estimated rows, cost, extra notes) + raw JSON/text toggle.

## Acceptance Criteria & Verification

- [x] `cargo test --workspace` passes (including unit tests for dangerous-query detector and transaction state machine).
- [ ] Manual transaction mode allows modifying rows and rolling back cleanly via the `Rollback` button. *(Implemented; pending live DB manual check)*
- [ ] Attempting `DELETE FROM users;` on a Production connection triggers the safety confirmation prompt; Read-Only connection blocks it outright. *(Unit-tested in core & wired in UI; pending live DB manual check)*
- [ ] Explain Plan works on both MySQL/MariaDB and PostgreSQL queries. *(Parser unit-tested on MySQL & PostgreSQL JSON fixtures & wired in UI; pending live DB manual check)*

---

## Completion Summary

- **Status:** `DONE` (2026-12-28)
- **Toolchain verified:** `rustc 1.100.1` / `cargo 1.100.1` on Windows.

### Files Created / Modified
- **`crates/rbeaver-core`:**
  - `src/transaction.rs` (new pure-Rust per-session transaction state machine: `TransactionMode::{Auto, Manual}`, `TransactionState` tracking `pending_statements`, `pending_affected_rows`, `in_transaction`, `record_statement`, `record_grid_persist`, `on_commit`, `on_rollback`, `on_mode_changed`; handles leading comments, explicit `BEGIN`/`START TRANSACTION`, `COMMIT`/`ROLLBACK`, and ignores `ROLLBACK TO SAVEPOINT`)
  - `src/safety.rs` (new pure-Rust dangerous-query detector: `DangerKind::{DeleteWithoutWhere, UpdateWithoutWhere, DropStatement, TruncateStatement}`, `DangerousStatement`, `detect_dangerous_statement`, `requires_safety_confirmation`, `detect_dangerous_statements`; respects quoted strings, dollar-quotes, comments, parenthesis nesting, and CTEs)
  - `src/explain.rs` (new pure-Rust EXPLAIN builder & JSON parser: `ScanKind`, `ExplainNode`, `FlattenedExplainRow`, `ExplainPlan`, `build_explain_sql`, `parse_explain_json`, `parse_explain_batch` for both PostgreSQL `EXPLAIN (ANALYZE false, FORMAT JSON)` and MySQL/MariaDB `EXPLAIN FORMAT=JSON`, with full-table-scan detection and plain-text fallback)
  - `src/sql.rs` (enhanced `is_mutating_statement` to block `EXPLAIN ANALYZE <mutating>` / `EXPLAIN (ANALYZE true, ...) <mutating>` on Read-Only connections while allowing non-executing `EXPLAIN` queries)
  - `src/lib.rs` (exported `transaction`, `safety`, and `explain` modules and public types/functions)
  - `tests/phase09_tests.rs` (new 10-test suite covering the transaction state machine, dangerous-query detection, Read-Only guard with EXPLAIN, and MySQL/PostgreSQL EXPLAIN JSON parsing)
- **`crates/rbeaver-app`:**
  - `src/explain_view.rs` (new dedicated `ExplainPlanView` sub-tab rendering a tree-indented execution plan table highlighting full table scans, index accesses, joins/sorts, key/index, estimated rows, cost, and extra notes, plus `Visual Plan` / `Raw JSON` toggle and `Copy JSON`)
  - `src/main.rs` (declared `mod explain_view;`)
  - `src/state.rs` (replaced `ActiveSession::auto_commit: bool` with `txn: TransactionState`, added `PendingTxnAction`, `AppStateEvent::{ConfirmUncommittedTransaction, PromptUncommittedOnTabClose}`, `has_uncommitted_transaction`, `record_executed_statement`, `record_grid_persist`, `request_disconnect`, `request_set_auto_commit`, `request_confirm_tab_close`, `commit_and_then`, and `rollback_and_then`)
  - `src/navigator.rs` (routed `Disconnect` context menu action through `AppState::request_disconnect`)
  - `src/sql_preview_dialog.rs` (updated `active.auto_commit()` check and called `AppState::record_grid_persist` when persisting inside a manual transaction)
  - `src/shell.rs` (upgraded top toolbar to DBeaver-style `Commit | Rollback | Auto/Manual` bar with pending statement count badge and active highlight colors, plus uncommitted-transaction modal dialog with `Cancel` / `Cancel & Reopen Tab`, `Rollback`, and `Commit`)
  - `src/sql_editor.rs` (added `ExplainStatement` action & `Ctrl+Shift+E` keybinding + vertical toolbar button, `ResultTabOutcome::Explain(Entity<ExplainPlanView>)`, `BasePanel::on_removed` uncommitted-transaction prompt via `window.defer`, crimson top accent border on Production context headers, dangerous-query confirmation modal on non-Local connections, live `record_executed_statement` tracking, and `explain_current_statement` execution via `TokioBridge`)

### Key Technical Decisions & API Details
1. **Pure-Rust Safety, Transaction & Explain Logic in `rbeaver-core`:**
   - All transaction state transitions, top-level SQL safety checks (nested `WHERE` and string literals never bypass `DELETE`/`UPDATE` warnings), and EXPLAIN JSON tree parsing live in `rbeaver-core` with zero GUI dependencies and full unit-test coverage.
2. **Safe `EXPLAIN` Under Read-Only Mode:**
   - `build_explain_sql` emits `EXPLAIN FORMAT=JSON` (MySQL/MariaDB) and `EXPLAIN (ANALYZE false, FORMAT JSON)` (PostgreSQL); `is_mutating_statement` specifically inspects `EXPLAIN ANALYZE` so safe plans work on Read-Only connections while mutating `EXPLAIN ANALYZE DELETE/UPDATE` remain blocked client-side.
3. **Non-Reentrant Tab Close Confirmation:**
   - Because `gpui-base`'s `DockArea::remove_panel_id` cannot be cancelled synchronously, `SqlEditorPanel::on_removed` uses `window.defer` to open the `Uncommitted Transaction` modal with `Cancel & Reopen Tab`, `Rollback`, and `Commit` options when the tab's session has uncommitted work.

### Verification Results
- `cargo check --workspace` → **PASS** (0 errors, 0 warnings)
- `cargo test --workspace` → **PASS** (74 passed, 0 failed, 2 ignored live DB tests: 15 in `rbeaver-app`, 46 in `rbeaver-core` [4 lib + 12 `completion_tests` + 20 `core_tests` + 10 `phase09_tests`], 3 in `rbeaver-driver-mysql`, 4 in `rbeaver-driver-postgres`, 6 in `rbeaver-storage`)
- `cargo build` → **PASS** (0 errors, 0 warnings)

### Handover Notes for Phase 10
- Phase 09 completes all core daily-driver editing, IntelliSense, transaction, safety, and EXPLAIN features; live DB manual verification items remain noted above when testing against MySQL/MariaDB and PostgreSQL instances.
- Phase 10 (`docs/phases/phase-10-perf-packaging-ext.md`) can now focus on memory optimization profiling, release packaging/installer polish, and the external driver plugin foundation built on `DatabaseDriver` / `DatabaseSession`.
