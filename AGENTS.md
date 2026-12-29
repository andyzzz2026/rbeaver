# AGENTS.md — RBeaver AI Agent Guidelines

**RBeaver** (`d:\projects\rbeaver`) is a lightweight, memory-optimized, native desktop Database IDE built in **Rust + GPUI (`gpui-kit` / `gpui-component`)**, inspired by DBeaver.

## Key Docs

- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) — Crate boundaries, core traits, GPUI + Tokio threading rules, SQL completion architecture, and memory invariants.
- [docs/ROADMAP.md](docs/ROADMAP.md) — Summary of completed core milestones and remaining work.
- [docs/EXTERNAL_DRIVERS.md](docs/EXTERNAL_DRIVERS.md) — Spec for out-of-process external drivers (`mssql`, `oracle`, `clickhouse`, `duckdb`).
- [docs/RELEASE.md](docs/RELEASE.md) — Release build and packaging guide.

## Engineering Invariants (Never Violate)

1. **Zero UI Thread Blocking:** Never run DB queries, TCP/TLS handshakes, SSH tunnel I/O, or SQLite disk I/O on the GPUI main thread. Always dispatch through the dedicated background Tokio runtime bridge (`TokioBridge`).
2. **Memory-First Design:**
   - Default query fetch limit is **200 rows** (streaming/paginated). Never eagerly `fetch_all()` unbounded tables.
   - Store query results in columnar/compact buffers (`ColumnBuffer` with `CompactString` / typed `Vec`), never `Vec<Vec<String>>`.
   - Use virtualized lists/tables for rendering grids and trees.
   - Lazy-load Database Navigator tree nodes only on expand.
3. **Production Safety First:**
   - Always honor `read_only` mode on connections before sending DML/DDL to the database.
   - Any grid edit (`Save`) or table schema modification (`ALTER TABLE` / `CREATE INDEX`) MUST show a **SQL Preview** before executing.
4. **Cross-Platform Code, Windows-First Verification:**
   - Keep code portable (avoid unnecessary Windows-only APIs outside platform `cfg` blocks).
   - Never silently change pinned GPUI versions (`gpui-kit = "=1.2.0"` / `gpui = "=0.3.0"`).

## Verification Commands

Run on Windows after making code changes:

```powershell
cargo check --workspace
cargo test --workspace
cargo build
```
