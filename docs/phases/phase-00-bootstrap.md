# Phase 00 — Bootstrap, Handover Docs & GPUI Hello Shell

- **Status:** `DONE`
- **Completed:** 2026-12-28
- **Prerequisites:** None
- **Target Scope:** Initialize the cross-session AI handover documentation, scaffold the Cargo workspace with all 5 crates, configure pinned `gpui-kit` (`gpui` + `gpui-component`) + `tokio` runtime bridge, and verify a native GPUI window compiles and runs cleanly on Windows (DirectX 11).

## Deliverables

1. **Cross-Session AI Handover Docs:**
   - `AGENTS.md`
   - `docs/ROADMAP.md`
   - `docs/ARCHITECTURE.md`
   - `docs/phases/phase-00-bootstrap.md` through `phase-09-perf-packaging-ext.md`
2. **Cargo Workspace & Crate Skeletons:**
   - Root `Cargo.toml` with workspace members and shared dependency versions.
   - `crates/rbeaver-core` (stub lib + module layout)
   - `crates/rbeaver-storage` (stub lib)
   - `crates/rbeaver-driver-mysql` (stub lib)
   - `crates/rbeaver-driver-postgres` (stub lib)
   - `crates/rbeaver-app` (native GPUI binary with `gpui-kit` / `gpui-component` initialized, `TokioBridge` runtime helper, and a minimal working dark-theme shell showing title bar, status bar, and placeholder panels).
3. **`.gitignore`** properly ignoring `/target`, local DB files, and IDE junk.

## Acceptance Criteria & Verification

- [x] `cargo check --workspace` passes with 0 errors.
- [x] `cargo test --workspace` passes.
- [x] `cargo build -p rbeaver-app` produces `target/debug/rbeaver-app.exe` cleanly on Windows.
- [x] Smoke launch of `rbeaver-app.exe` initializes GPUI + `gpui-component` + `TokioBridge` without panicking.

---

## Completion Summary

- **Status:** `DONE` (2026-12-28)
- **Toolchain verified:** `rustc 1.100.1` / `cargo 1.100.1` on Windows (DirectX 11 via `gpui_renderer_d3d11` + `gpui_platform_windows`).

### Files Created
- **Handover & Docs:**
  - `AGENTS.md`
  - `docs/ROADMAP.md`
  - `docs/ARCHITECTURE.md`
  - `docs/phases/phase-00-bootstrap.md` … `docs/phases/phase-09-perf-packaging-ext.md` (all 10 phase specs)
- **Workspace & Crates:**
  - `.gitignore`
  - `Cargo.toml` (workspace root, resolver 3, edition 2024)
  - `crates/rbeaver-core/{Cargo.toml, src/lib.rs}`
  - `crates/rbeaver-storage/{Cargo.toml, src/lib.rs}`
  - `crates/rbeaver-driver-mysql/{Cargo.toml, src/lib.rs}`
  - `crates/rbeaver-driver-postgres/{Cargo.toml, src/lib.rs}`
  - `crates/rbeaver-app/{Cargo.toml, src/main.rs, src/tokio_bridge.rs}`

### Key Technical Decisions & Verified APIs
1. **Single-Crate UI Facade (`gpui-kit = "=1.2.0"`):**
   - `gpui-kit 1.2.0` bundles version-matched `gpui = "=0.3.0"`, `gpui_platform`, `gpui-base`, `gpui-component 1.2.0`, and `gpui-kit-assets 1.2.0`.
   - Enabled feature `tree-sitter-sql` (pulls in `tree-sitter-sequel` without compiling 30+ unrelated languages).
   - Verified entry point pattern:
     ```rust
     gpui_kit::application()
         .with_assets(gpui_kit::assets::Assets)
         .run(|cx| {
             gpui_kit::init(cx);
             Theme::change(ThemeMode::Dark, None, cx);
             gpui_kit::open_window(options, cx, |_, cx| cx.new(|_| ...))
                 .detach_and_log_err(cx);
         });
     ```
   - Styling helpers like `.font_semibold()` come from `gpui_kit::base::StyledExt`.
   - Confirmed `gpui_kit::component` ships built-in modules for `dock`, `table`, `tree`, `input` (Rope Code Editor), `highlighter`, `resizable`, `tab`, `toolbar`, `status_bar`, `dialog`, `menu`, `popover`, `select`, `combobox`, `pagination`, `sidebar`, `form`, `theme`.
2. **Tokio Runtime Bridge (`crates/rbeaver-app/src/tokio_bridge.rs`):**
   - `TokioBridge::init()` starts a multi-threaded Tokio runtime (`rbeaver-tokio-worker`).
   - `TokioBridge::spawn(fut)` returns a `tokio::sync::oneshot::Receiver<T>` awaitable directly inside `cx.spawn(...)` on the GPUI main loop without blocking UI frames.
3. **Zero-Warning Manifest Hygiene:**
   - Rust 1.100 warns on unused `[workspace.dependencies]`. Future phase dependencies (Phase 01: `rusqlite`, `keyring`, `directories`, `compact_str`, `serde`, `uuid`, `chrono`, `thiserror`, `anyhow`, `async-trait`, `tokio-util`, `bytes`; Phase 02: `mysql_async`, `tokio-postgres`, `tokio-postgres-rustls`, `rustls`, `webpki-roots`, `russh`, `futures`) are pinned in comments in root `Cargo.toml` — uncomment them as each phase activates them.

### Verification Results
- `cargo check --workspace` → **PASS** (0 errors, 0 warnings)
- `cargo test --workspace` → **PASS** (5/5 unit tests passed across all 5 crates, including `tokio_bridge::tests::bridge_executes_async_work_off_thread`)
- `cargo build -p rbeaver-app` → **PASS** (0 warnings, incremental rebuild ~14s)
- Smoke launch (`target/debug/rbeaver-app.exe`): `SMOKE_OK: PID=4800 alive after 2s, WorkingSet=81.28MB` (unoptimized debug build).

### Handover Notes for Phase 01
- Uncomment the Phase 01 workspace dependencies in root `Cargo.toml` (`tokio-util`, `async-trait`, `anyhow`, `thiserror`, `serde`, `serde_json`, `compact_str`, `bytes`, `uuid`, `chrono`, `rusqlite`, `keyring`, `directories`) and add only what each crate uses to keep builds warning-free.
- Do NOT touch `rbeaver-app` UI in Phase 01; keep Phase 01 strictly focused on `rbeaver-core` and `rbeaver-storage` + comprehensive unit tests.
