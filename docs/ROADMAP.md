# RBeaver Roadmap

## Completed Core (v0.1 Foundation — 2026-12-28)

All 11 core development phases (`00`–`10`) are complete (detailed phase specs were removed after completion and remain available in git history):

- **Core & Storage:** `rbeaver-core` domain contracts, columnar `ColumnBuffer`/`ResultBatch`, schema diff helpers, SQLite persistence (`rbeaver-storage`), and OS Keyring secret storage.
- **Connectivity & Drivers:** Built-in pure-Rust SSH tunneling (`russh`), MySQL/MariaDB (`mysql_async`), and PostgreSQL (`tokio-postgres` + `rustls`).
- **Desktop Shell & Navigator:** GPUI (`gpui-kit 1.2` / `gpui 0.3`) dockable IDE layout, connection modal, and lazy-loading database navigator tree.
- **SQL Editor & IntelliSense:** Multi-tab SQL editor with background execution/cancellation, clause-aware SQL auto-suggestion, scope/forward-alias resolution, and LRU catalog cache shared with the filter bar.
- **Data Grid & Editing:** Virtualized result grid, server-side sorting, SQL filter bar, export, Value Inspector side panel, and inline editing with SQL Preview.
- **Schema Designer & Safety:** Database object viewer, visual Table Detail Designer with DDL SQL Preview, transactions (`auto_commit`/`commit`/`rollback`), production safety guards (`read_only`, env tags), and Explain Plan.
- **Performance, Packaging & Extensibility:** `Arc`-backed grid state, memory benchmark harness (`memory_bench`), Windows release packaging (`target\release\rbeaver.exe`), and the external driver plugin foundation (`rbeaver-core::external_driver`).

## Remaining / Upcoming

- **Special Data Types & Data Grid UX Backlog:**
  - **PostgreSQL Complex Types:**
    - `Range` & `Multirange` (`int4range`, `numrange`, `tsrange`, `tstzrange`, `daterange`, `*multirange`).
    - `Full-Text Search` (`tsvector`, `tsquery`).
    - Generalized arrays for all element types (`jsonb[]`, `numeric[]`, `date[]`, `timestamptz[]`, `inet[]`, custom enum arrays) and multi-dimensional arrays (`int[][]`, `text[][]`).
    - PostGIS (`geometry`, `geography` — EWKB ↔ WKT decoding/encoding).
  - **MySQL / MariaDB Specialized Types:**
    - Spatial / GIS (`GEOMETRY`, `POINT`, `LINESTRING`, `POLYGON`, ...): decode 4-byte SRID + WKB → WKT for display and emit `ST_GeomFromText(...)` / `ST_GeomFromWKB(...)` for `UPDATE` / `INSERT`.
    - Friendly `BIT(size)` formatting (`b'101'`) and optional boolean checkbox toggle for `BIT(1)` / `TINYINT(1)`.
  - **Data Grid & Value Inspector UX:**
    - Enum value dropdown selector for `ENUM` columns (MySQL & PostgreSQL).
    - **Load from File / Save to File** and inline image preview (PNG/JPEG/WebP) for `BLOB` / `bytea` cells.
    - Editable Hex Editor mode in Value Inspector for small binary payloads.
- **External Driver Workers:** Implement concrete out-of-process drivers for **MSSQL**, **Oracle**, **ClickHouse**, and **DuckDB** following [EXTERNAL_DRIVERS.md](EXTERNAL_DRIVERS.md) and [drivers.example.json](drivers.example.json) (plus optional ADBC / Arrow Flight SQL transports and auto-download UI with SHA-256 verification).
- **Live DB QA:** Run manual end-to-end QA against live MySQL/MariaDB and PostgreSQL instances (including the ignored integration tests).
