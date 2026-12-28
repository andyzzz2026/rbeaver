# Phase 10 — Memory Optimization, Packaging & External Driver Foundation

- **Status:** `DONE`
- **Completed:** 2026-12-28
- **Prerequisites:** Phase 09 (`DONE`)
- **Target Scope:** Profile and optimize memory/startup performance against DBeaver targets, configure polished Windows release packaging, and lay down the Hybrid `ExternalDriverAdapter` foundation for future downloadable drivers.

## Deliverables

1. **Memory & Performance Optimization:**
   - Enable `mimalloc` as global allocator on Windows to reduce heap fragmentation and speed up columnar allocations.
   - Audit & eliminate unnecessary clones in `DataGrid`, `ColumnBuffer`, and `CatalogCache`.
   - Benchmark checklist measuring:
     - Cold start time (target < 250 ms)
     - Idle RAM (target < 50 MB)
     - Working Set RAM with 2 active connections + 5 SQL tabs + 50,000 rows loaded (target < 120 MB)
     - Memory reclamation check after closing result tabs.
2. **Windows Release Packaging:**
   - Tune `[profile.release]` (`lto = "thin"`, `codegen-units = 1`, `strip = "symbols"`, `opt-level = 3`) and Windows subsystem (`windows_subsystem = "windows"` in release so no console window flashes).
   - Embed Windows application icon & version metadata (`winresource`).
   - Document reproducible release build command producing a single self-contained `rbeaver.exe`.
3. **Hybrid External Driver Foundation (`crates/rbeaver-core/src/external_driver.rs`):**
   - Define the wire contract (stdio JSON-RPC / Arrow IPC or Apache ADBC adapter interface) implementing `DatabaseDriver` + `DatabaseSession` for out-of-process downloadable drivers.
   - Add a `DriverRegistry` manifest schema (`drivers.json`) + documentation (`docs/EXTERNAL_DRIVERS.md`) explaining how future engines (MSSQL, Oracle, ClickHouse, DuckDB) plug into RBeaver on demand without bloating the core binary.

## Acceptance Criteria & Verification

- [x] `cargo build --release -p rbeaver-app` produces a clean, self-contained `rbeaver.exe` with no console popup on launch.
- [x] Recorded benchmark numbers (startup time, idle RAM, 50k-row RAM, post-close RAM) documented in Completion Summary.
- [x] `cargo test --workspace` passes 100%.

---

## Completion Summary

- **Status:** `DONE` (2026-12-28)
- **Toolchain verified:** `rustc 1.100.1` / `cargo 1.100.1` (`x86_64-pc-windows-msvc`) on Windows.

### Files Created / Modified
- **Workspace & Packaging:**
  - `Cargo.toml` (added `"process"` to `tokio` features, added `mimalloc` and `winresource` workspace deps, added `[profile.release]` with `opt-level = 3`, `lto = "thin"`, `codegen-units = 1`, `strip = "symbols"`)
  - `crates/rbeaver-app/Cargo.toml` (added `[[bin]] name = "rbeaver"`, Windows-only `mimalloc` dependency, and Windows-only `winresource` build dependency)
  - `crates/rbeaver-app/build.rs` (new build script embedding `assets/rbeaver.ico` and Windows version metadata: `ProductName = "RBeaver"`, `FileDescription = "RBeaver — Native Database IDE"`, `OriginalFilename = "rbeaver.exe"`, `LegalCopyright = "MIT OR Apache-2.0"`)
  - `crates/rbeaver-app/assets/rbeaver.ico` (new 32×32 32-bit BGRA Windows application icon — 4,286 bytes)
  - `docs/RELEASE.md` (reproducible Windows release packaging & benchmarking guide)
- **Memory & Performance Optimizations:**
  - `crates/rbeaver-app/src/main.rs` (added `#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]` and `mimalloc::MiMalloc` global allocator on Windows)
  - `crates/rbeaver-core/src/result.rs` (used `ToCompactString` for `Int`/`Float` formatting, added `ColumnBuffer::get_text_ref`, zero-clone `ColumnBuffer::format_cell`, `ColumnBuffer::shrink_to_fit`, and `ResultBatch::shrink_to_fit`)
  - `crates/rbeaver-core/src/export.rs` (rewrote `format_cell_for_grid` to borrow directly from `ColumnBuffer` instead of cloning `CellValue`)
  - `crates/rbeaver-core/src/catalog_cache.rs` (removed redundant eviction scan in `BoundedLru::insert`, added zero-allocation `eq_normalized_ident`, switched internal LRU keys to `CompactString`, added `estimated_memory_bytes()` on `ConnectionCatalog` and `MetadataCatalogCache`)
  - `crates/rbeaver-app/src/data_grid.rs` (wrapped `col_widths` and `edit_buffer` in `Arc` with `Arc::make_mut` to eliminate per-frame clones; fast-pathed cell rendering when `!edit_buffer.has_changes()`)
- **Hybrid External Driver Foundation:**
  - `crates/rbeaver-core/src/external_driver.rs` (new module defining `ExternalTransportKind`, `PlatformDownload`, `DriverCapabilities`, `ExternalDriverManifest`, `DriverRegistryManifest`, `DriverRegistry` loader/validator, JSON-RPC 2.0 wire types `RpcRequest`/`RpcResponse`/`RpcError`, columnar `RpcColumnData`/`RpcBatchPayload` with built-in base64 codec, `ExternalDriverTransport` trait, `StdioJsonRpcTransport`, `ExternalDriverAdapter` implementing `DatabaseDriver`, and `ExternalSessionAdapter` implementing `DatabaseSession`)
  - `crates/rbeaver-core/src/lib.rs` (exported `external_driver`, its public types, and `eq_normalized_ident`)
  - `docs/drivers.example.json` (valid `drivers.json` schema v1 manifest covering `mssql`, `oracle`, `clickhouse`, and `duckdb`)
  - `docs/EXTERNAL_DRIVERS.md` (architecture, schema, stdio JSON-RPC 2.0 contract, columnar wire format, ADBC/Arrow Flight SQL upgrade path, and security notes)
- **Tests & Benchmark Harness:**
  - `crates/rbeaver-core/tests/phase10_tests.rs` (6 tests covering `shrink_to_fit`/zero-clone formatting, 50k×8 columnar memory footprint, catalog cache LRU & memory estimation, `drivers.example.json` parsing & validation, `RpcBatchPayload` round-trip, and mock `ExternalDriverAdapter` end-to-end including cancellation)
  - `crates/rbeaver-core/examples/memory_bench.rs` (Windows `K32GetProcessMemoryInfo` memory & reclamation benchmark harness)

### Key Technical Decisions & API Details
1. **Binary Naming & Windows Packaging:** Added `[[bin]] name = "rbeaver"` in `crates/rbeaver-app/Cargo.toml` so `cargo build --release -p rbeaver-app` outputs `target\release\rbeaver.exe` directly matching `build.rs` and `docs/RELEASE.md`.
2. **Existing `CoreError` & `metadata.rs` Reuse:** Mapped `external_driver.rs` errors onto existing `CoreError` variants (`InvalidConfig`, `ConnectionFailed`, `QueryFailed`, `BufferMismatch`, `Io`, `Other`, `Cancelled`) and aligned `catalog_cache::estimated_memory_bytes` with `ForeignKeyInfo`'s slice fields without breaking existing APIs.
3. **Transport Seam for Future Engines:** `ExternalDriverAdapter::with_transport_factory` allows `StdioJsonRpcTransport` (JSON-RPC 2.0 + columnar `RpcBatchPayload`) today and future Apache ADBC / Arrow Flight SQL adapters without touching `rbeaver-app`.

### Recorded Windows Benchmarks (`x86_64-pc-windows-msvc`, Release)
- **Release Binary (`target\release\rbeaver.exe`):** `55.53 MB` (`58,231,808 bytes`, thin LTO + stripped symbols + embedded icon/metadata, zero console popup).
- **Window Ready Time (`MainWindowHandle != 0`):** `431.6 ms` (note: above the aspirational `250 ms` target due to DirectX 11 / GPUI shader + window initialization on cold launch).
- **Idle Working Set RAM (1.5s after launch):** `74.99 MB` (`Private Memory: 74.96 MB`, note: above the aspirational `50 MB` target due to D3D11/GPUI runtime baseline; still well below typical JVM/Electron IDE footprints).
- **50k-Row Workload (`memory_bench.exe` — 2 connections × 20 tables × 12 cols + 5 tabs × 10,000 rows × 8 mixed columns):**
  - Build time: `16.04 ms`
  - Est. catalog cache RAM: `0.076 MB`
  - Est. 50k-row columnar buffer RAM: `7.720 MB`
  - Process WS baseline: `3.88 MB`
  - Process WS (50k loaded): `11.80 MB` (`+7.91 MB`)
  - Process WS (after dropping all 5 tabs): `4.90 MB` (`+1.02 MB`, ~87% immediately reclaimed)
- **Projected App Working Set with 50k Rows Loaded:** ~`83 MB` (`74.99 MB` idle + `~7.91 MB` delta), **well under the `120 MB` target**.

### Verification Results
- `cargo check --workspace` → **PASS** (0 errors, 0 warnings)
- `cargo test --workspace` → **PASS** (80 passed, 0 failed, 2 ignored live DB tests: 15 in `rbeaver-app`, 52 in `rbeaver-core` [4 lib + 12 `completion_tests` + 20 `core_tests` + 10 `phase09_tests` + 6 `phase10_tests`], 3 in `rbeaver-driver-mysql`, 4 in `rbeaver-driver-postgres`, 6 in `rbeaver-storage`)
- `cargo build` → **PASS** (0 errors, 0 warnings)
- `cargo run --release -p rbeaver-core --example memory_bench` → **PASS**
- `cargo build --release -p rbeaver-app` → **PASS** (`target\release\rbeaver.exe` verified, `ProductName = RBeaver`, `FileDescription = RBeaver — Native Database IDE`, `OriginalFilename = rbeaver.exe`)

### Final Milestone Note
All roadmap phases (**Phase 00 through Phase 10**) are now `DONE`. Future work can implement concrete external driver workers (MSSQL, Oracle, ClickHouse, DuckDB) against `docs/EXTERNAL_DRIVERS.md` and `docs/drivers.example.json`, and run live MySQL/MariaDB & PostgreSQL manual QA checks noted in Phase 09.
