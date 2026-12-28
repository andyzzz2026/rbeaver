# Phase 03 — App Shell, Connection Modal & Lazy Navigator

- **Status:** `DONE`
- **Completed:** 2026-12-28
- **Prerequisites:** Phase 02 (`DONE`)
- **Target Scope:** Build the DBeaver-inspired main GPUI desktop shell using `gpui-component`'s `DockArea`, full Connection Manager dialog (with TLS + SSH Tunnel + Read-Only/Env Tag), and the lazy-loaded Database Navigator sidebar tree.

## Deliverables

1. **Main Desktop Shell (`crates/rbeaver-app`):**
   - `DockArea`-based workspace layout:
     - **Top Toolbar:** New Connection button, New SQL Editor button, Active Connection dropdown, Active Database/Schema dropdown, Transaction status & Commit/Rollback buttons (wired to active session), Environment color accent (`PROD` / `STAGING` / `DEV` / `LOCAL`).
     - **Left Dock:** `Connections` Database Navigator panel (collapsible/resizable).
     - **Center Dock:** Tab host (placeholder empty state ready for Phase 04 SQL Editor & Phase 07 Object Viewer tabs).
     - **Bottom Status Bar:** Active profile, Timezone (`GMT+07:00`), connection latency/status, RAM indicator.
2. **Connection Manager Dialog (Create / Edit / Duplicate / Delete / Test):**
   - Engine selector (`MySQL`, `MariaDB`, `PostgreSQL`) with default port auto-fill (`3306` / `5432`).
   - Tabbed form:
     - **General:** Connection Name, Host, Port, Username, Password, Default Database.
     - **SSH Tunnel:** Enable toggle, SSH Host, SSH Port (`22`), SSH User, Auth Mode (`Password` vs `Private Key` file path + optional passphrase).
     - **SSL / TLS:** Mode (`Disabled`, `Prefer`, `Require`, optional CA cert path).
     - **Safety:** Environment Tag (`Local`, `Dev`, `Staging`, `Production`) + Read-Only checkbox.
   - **Test Connection** button executing async connect + ping via `TokioBridge` with inline latency/error feedback.
   - Persists config via `rbeaver-storage` SQLite and secrets via OS Keyring.
3. **Lazy Database Navigator Tree:**
   - Displays saved connections with engine icons (MySQL/MariaDB/Postgres) and active green status dot.
   - Quick filter input box at top of sidebar (matching DBeaver's `user` filter box) filtering connections, databases, and loaded tables live.
   - **Lazy loading on expand:**
     - Expand Connection → connects & loads `Databases`.
     - Expand Database → loads `Tables`, `Views`, `Indexes`, `Procedures`, `Triggers` folders; bold-highlights active database (`seeker`).
     - Context menu on Connection (Connect / Disconnect / Edit / Delete / New SQL Script) and on Database (Set Active / Refresh / Open Object Viewer).

## Acceptance Criteria & Verification

- [x] `cargo build -p rbeaver-app` compiles cleanly on Windows.
- [x] Persistence & Keyring integration verified (`LocalStore` + `KeyringSecretStore` off-thread via `TokioBridge::spawn_blocking`, no plaintext passwords in SQLite, `tls_ca_cert_path` persisted with `#[serde(default)]`).
- [x] Virtualized `Tree` (`uniform_list`) lazily loads databases, object folders, and table columns/indexes on `TreeEvent::Expanded` via `TokioBridge` without blocking the UI thread.

---

## Completion Summary

- **Status:** `DONE` (2026-12-28)
- **Toolchain verified:** `rustc 1.100.1` / `cargo 1.100.1` on Windows.

### Files Created / Modified
- **`crates/rbeaver-core`:**
  - `src/config.rs` (added backward-compatible `#[serde(default)] pub tls_ca_cert_path: Option<String>` to `ConnectionConfig`)
- **`crates/rbeaver-app`:**
  - `Cargo.toml` (added workspace deps `chrono`, `uuid`)
  - `src/tokio_bridge.rs` (added `TokioBridge::spawn_blocking` for off-thread SQLite & OS Keyring I/O)
  - `src/state.rs` (`AppState` entity, `ActiveSession`, `AppStateEvent`, `ConnectionDialogMode`, driver factory `driver_for_engine`, `duplicate_connection_config`, environment color/badge helpers, `local_timezone_label`, Windows/Linux `current_process_memory_mb`, and unit tests)
  - `src/connection_dialog.rs` (`ConnectionDialogView` modal using `WindowExt::open_dialog`: Engine selector with default port auto-fill, 4-tab form — General, SSH Tunnel, SSL/TLS, Safety — async `Test Connection` with latency/version feedback, async Keyring secret pre-loading on Edit/Duplicate, Save to SQLite + OS Keyring)
  - `src/navigator.rs` (`NavigatorPanel` implementing `gpui_component::dock::Panel` + `BasePanel`, live quick-filter `Input`, virtualized `Tree` with `TreeEvent::Expanded` lazy loading for Connections → Databases → Tables/Views/Procedures/Triggers/Events/Sequences → Columns/Indexes, active database bold highlight, right-click context menus, and unit tests)
  - `src/workspace_panels.rs` (`WelcomePanel` empty state + `PlaceholderTabPanel` for SQL Editor & Object Viewer tabs ready for Phase 04 & Phase 07)
  - `src/shell.rs` (`RBeaverShell`: top 3px environment accent bar, Top Toolbar with Sidebar toggle, `+ Connection`, `New SQL`, Active Connection & Active Database dropdowns, Transaction Auto/Manual + Commit/Rollback controls, `DockArea` with Left `NavigatorPanel` and Center tab host, Bottom Status Bar with active profile/version, status message, latency, timezone, and live RAM indicator)
  - `src/main.rs` (wired `RBeaverShell` into `gpui_kit::open_window` with `gpui_kit::assets::Assets` and dark theme)

### Key Technical Decisions & API Details
1. **`gpui-kit 1.2.0` / `gpui-component 1.2.0` Dock & Panel Integration:**
   - `DockSkin::dock_area(...)` constructs the skinned `DockArea`; panels implement both `gpui_component::dock::BasePanel` (`gpui_base::dock::Panel`) and `gpui_component::dock::Panel`, and are wrapped via `panel_handle(entity)` before calling `DockLayout::tabs().panel_view(...)` or `DockArea::add_panel_view(...)`.
   - `gpui_kit::open_window` automatically wraps the root view in `gpui_base::Root`, enabling `WindowExt::open_dialog`, `WindowExt::open_alert_dialog`, tooltips, and context menus out of the box.
2. **Test Macro Shadowing Gotcha with `gpui_kit::*`:**
   - Because `gpui_kit::*` exports `gpui_kit::test`, any `#[cfg(test)] mod tests` inside a file that does `use gpui_kit::*;` MUST import specific items instead of `use super::*;` so Rust's built-in `#[test]` attribute is not shadowed.
3. **Zero UI Thread Blocking:**
   - All SQLite (`LocalStore`), OS Keyring (`KeyringSecretStore`), driver `connect` / `test_connection`, metadata `list_*`, `set_active_database`, and transaction calls are dispatched via `TokioBridge::spawn` / `TokioBridge::spawn_blocking`.

### Verification Results
- `cargo check --workspace` → **PASS** (0 errors, 0 warnings)
- `cargo test --workspace` → **PASS** (32 passed, 0 failed, 2 ignored live DB tests; 7 tests in `rbeaver-app`)
- `cargo build` → **PASS** (0 errors, 0 warnings)

### Handover Notes for Phase 04
- `RBeaverShell::open_sql_editor_tab(...)` in `crates/rbeaver-app/src/shell.rs` currently spawns `PlaceholderTabPanel` (`PlaceholderTabKind::SqlEditor`) in `DockPlacement::Center`. Replace that with the real `SqlEditorPanel` in Phase 04.
- `AppState` (`crates/rbeaver-app/src/state.rs`) already exposes `sessions: HashMap<Uuid, ActiveSession>` (holding `Arc<dyn DatabaseSession>`, `active_database`, `auto_commit`) and `active_connection_id`, ready for `SqlEditorPanel` to execute streaming queries (`session.execute_query(request, cancel)`) via `TokioBridge` and record history via `LocalStore::add_query_history`.
- `gpui-kit` already has the `tree-sitter-sql` feature enabled in workspace `Cargo.toml`, and `gpui_component::input::{Editor, EditorState}` is available for the multi-line SQL code editor.
