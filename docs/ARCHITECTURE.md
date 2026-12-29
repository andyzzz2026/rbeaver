# RBeaver Technical Architecture

This document is the single source of truth for RBeaver's architecture across all development phases.

## 1. Design Goals

- **Native & GPU-Accelerated:** Built with Rust + `gpui-kit` (`gpui` 0.3 + `gpui-component` 1.2), rendering via DirectX 11 on Windows (Metal on macOS, Vulkan on Linux) at 60–120 FPS.
- **Memory-Optimized:** Target < 100 MB Working Set RAM for typical multi-connection sessions. Immediate RAII cleanup on tab close (no JVM/GC overhead).
- **Hybrid Driver Model:**
  - **Built-in Pure-Rust Drivers (MVP):** `tokio-postgres` (PostgreSQL) and `mysql_async` (MySQL/MariaDB), plus Pure-Rust SSH Tunneling (`russh`). Zero external runtime dependencies, ~3–5 MB total overhead.
  - **Pluggable External Drivers (Foundation Done, Workers Pending):** Same `DatabaseDriver` / `DatabaseSession` traits wrap out-of-process JSON-RPC (`StdioJsonRpcTransport`) or future Apache ADBC / Arrow Flight SQL adapters for heavy/specialized engines (Oracle, MSSQL, ClickHouse, DuckDB). See [EXTERNAL_DRIVERS.md](EXTERNAL_DRIVERS.md).
- **DBeaver-Familiar Ergonomics:** Dockable IDE layout, lazy connection tree, multi-tab SQL editor, virtualized result grid with server-side column header sorting (`Order by <col> ASC/DESC`), SQL filter bar, Value Inspector side panel, inline grid editing with SQL Preview, and visual Table Detail Designer (Columns/Indexes + DDL SQL Preview).

## 2. Cargo Workspace Layout

```text
d:\projects\rbeaver\
├── Cargo.toml                         # Workspace root (shared deps & pinned versions)
├── AGENTS.md                          # AI agent guidelines & engineering invariants
├── docs/
│   ├── ROADMAP.md                     # Completed summary & remaining items
│   ├── ARCHITECTURE.md                # This file
│   ├── EXTERNAL_DRIVERS.md            # Out-of-process external driver spec & JSON-RPC contract
│   ├── drivers.example.json           # Example drivers.json registry manifest
│   └── RELEASE.md                     # Release build & packaging guide
└── crates/
    ├── rbeaver-core/                  # Core traits, ConnectionConfig, ColumnBuffer, ResultBatch, SQL/DDL helpers, SSH tunnel
    ├── rbeaver-storage/               # SQLite local persistence (connections, query history, scripts) + OS Keyring secrets
    ├── rbeaver-driver-mysql/          # MySQL & MariaDB driver built on mysql_async
    ├── rbeaver-driver-postgres/       # PostgreSQL driver built on tokio-postgres + rustls
    └── rbeaver-app/                   # Desktop binary: GPUI + gpui-component UI + Tokio runtime bridge
```

## 3. Threading & Async Runtime Bridge

GPUI runs its UI event loop on the main thread (using its own executor based on `smol` / platform main dispatcher), while database drivers (`tokio-postgres`, `mysql_async`) and `russh` require **Tokio**.

**Invariant:**
- `rbeaver-app` initializes a global/shared multi-threaded `tokio::runtime::Runtime` (`TokioBridge`) at startup.
- UI views dispatch async DB/SSH/Storage operations to `TokioBridge::spawn(...)` and await results via `oneshot` / `mpsc` channels bridged cleanly into GPUI `cx.spawn(...)`.
- Every long-running query carries a `tokio_util::sync::CancellationToken` so the UI Cancel button aborts both the local future and sends server-side cancel (`KILL QUERY` for MySQL, `CancelToken` for PostgreSQL).

## 4. Memory Optimization Rules

1. **Columnar Storage (`ColumnBuffer`):** Result batches store data column-by-column (`Vec<Option<i64>>`, `Vec<Option<f64>>`, `Vec<Option<CompactString>>`, `Vec<Option<Bytes>>`) instead of `Vec<Vec<String>>`.
2. **Default Pagination / Streaming (200 rows):** Queries stream at most `fetch_limit` (default `200`) rows per fetch unless the user explicitly increases the page size or clicks Fetch All.
3. **Virtualized UI Components:** Use `gpui-component` virtualized `Table` and `Tree` so only visible rows/nodes are painted.
4. **Lazy Metadata Tree:** Never eagerly load tables for all databases on connect. Fetch databases on connection expand, tables/views/etc. on database expand, columns/indexes on table expand or detail open.
5. **Immediate Deallocation:** Closing a result tab drops its `ResultBatch` immediately.

## 5. Key Core Contracts (`rbeaver-core`)

- `EngineKind`: `MySql`, `MariaDb`, `PostgreSql` (extensible via `external_driver`).
- `EnvironmentTag`: `Local`, `Dev`, `Staging`, `Production` (drives UI safety accents & warnings).
- `SshTunnelConfig`: `host`, `port`, `username`, `auth` (`Password` | `PrivateKey { path, has_passphrase }`).
- `ConnectionConfig`: ID, name, engine, host, port, username, default_database, TLS mode, optional `SshTunnelConfig`, `read_only`, `env_tag`. *(Secrets stored ONLY in OS Keyring via `rbeaver-storage`, never plain text in SQLite!)*
- `ColumnMeta`: `name` (display/alias), `original_name` (actual column name for server-side `ORDER BY` & `UPDATE`), `source_table`, `source_schema`, `data_type` (`ColumnType`), `raw_type_name`, `is_primary_key`, `nullable`.
- `DatabaseSession`: Async trait abstracting metadata inspection, streaming query execution, cancellation, active DB switching, transaction lifecycle (`set_auto_commit`, `commit`, `rollback`), and dialect DDL generation.

## 5.1. SQL Auto-Suggestion & IntelliSense Architecture

Inspired by **DBeaver** and **JetBrains DataGrip**, SQL completion is split cleanly into 3 layers so core logic is 100% pure-Rust, fast (< 10ms), and unit-testable without a GUI:

1. **Metadata Catalog Cache (`rbeaver-core::catalog_cache`):**
   - Per-connection, lazy-populated, memory-bounded LRU cache storing databases/schemas, tables/views, columns (name, type, PK/nullable), foreign keys, and (for PostgreSQL) optional extension functions (`pg_proc`).
   - Triggering `database.<Ctrl+Space>` lazily fetches tables for that specific database if not yet cached, without blocking the UI thread.
2. **Pure-Rust SQL Context & Scope Analyzer (`rbeaver-core::completion`):**
   - Tokenizes & analyzes the active SQL statement around cursor offset (fault-tolerant on incomplete SQL like `select * fr` or `select rr. from seeker.resume_revision rr`).
   - Resolves:
     - **Expected Clause Context:** `StatementStart`, `SelectList`, `AfterSelectExpr` (ranks `FROM` #1), `TableReference` (after `FROM`/`JOIN`/`UPDATE`/`INTO`), `QualifiedObject(prefix.)`, `WhereOrFilter`, `JoinOn`, `GroupBy`/`OrderBy`, `InsertColumns`, `UpdateSet`, `TypeCast(::)`.
     - **Scope Table & Forward Alias Resolution:** Parses `FROM` / `JOIN` / `WITH` (CTEs) / subquery aliases across the entire statement so typing `rr.` BEFORE `FROM ... rr` still resolves columns of `resume_revision`.
     - **Dialect Registry:** Separate dictionaries for `MySql`, `MariaDb`, and `PostgreSql` (keywords, clauses, built-in functions, data types, identifier quoting `` ` `` vs `"`).
     - **Scoring & Ranking Engine:** Exact prefix > camel/snake-case acronym > substring match, boosted by clause relevance (e.g., `select * fr` puts keyword `from` above `convert_from()`), with **smart case preservation** (`SELE` → `SELECT`, `select * fr` → `from`).
3. **GPUI Editor Adapter (`rbeaver-app` via `gpui-component` `CompletionProvider`):**
   - Implements `gpui_kit::component::input::CompletionProvider` (backed by `lsp_types::CompletionItem`, `ShowCompletions` on `Ctrl+Space`, plus dot-trigger `.`).
   - **Single-Match Instant Auto-Complete:** When `Ctrl+Space` yields exactly 1 high-confidence match (`SELE` → `SELECT`), immediately applies the text edit without popping up a menu; when > 1 match exists, opens the caret-anchored ranked popup with kind icons (`Keyword`, `Table`, `Column`, `Function`, `Database`, `Snippet`) and type/origin details.
   - Shared across both the **SQL Editor** and the **Data Grid SQL Filter Bar**.

## 6. Pinned Toolchain & Key Dependencies

- **Rust Edition:** `2024` (verified on `rustc 1.100.1`).
- **UI Stack:** `gpui-kit = "1.2.0"` (bundles matching `gpui = "=0.3.0"`, `gpui-component = "1.2.0"`, `gpui-kit-assets = "1.2.0"`, `tree-sitter-sql` feature).
- **Async / Networking:** `tokio`, `tokio-util`, `async-trait`, `futures`.
- **Drivers & SSH:** `mysql_async`, `tokio-postgres`, `tokio-postgres-rustls`, `rustls`, `russh`.
- **Storage & Memory:** `rusqlite` (bundled), `keyring`, `compact_str`, `bytes`, `serde`, `serde_json`, `uuid`, `chrono`, `thiserror`, `anyhow`.

## 7. Release Packaging & Verified Baseline (Windows `x86_64-pc-windows-msvc`)

- **Binary:** `cargo build --release -p rbeaver-app` outputs `target\release\rbeaver.exe` (~55.5 MB, thin LTO, stripped symbols, embedded icon/metadata).
- **Runtime Memory & Startup:** Cold launch ~432 ms; idle Working Set ~75 MB (D3D11/GPUI baseline); 50k-row mixed workload adds ~7.9 MB (~83 MB projected total, ~87% reclaimed on tab drop). Re-measure with `cargo run --release -p rbeaver-core --example memory_bench`.
