<div align="center">

<img src="crates/rbeaver-app/assets/rbeaver.svg" alt="RBeaver Icon" width="120" />

<h1>RBeaver</h1>

<p><strong>A lightweight, memory-optimized, native desktop Database IDE built in Rust and GPUI.</strong></p>

<p>
  <strong>English</strong> • <a href="README.vi.md">Tiếng Việt</a>
</p>

<p>
  <img src="https://img.shields.io/badge/Platform-Windows%2010%20%2F%2011%20(x64)-0078D6?style=flat-square&logo=windows&logoColor=white" alt="Platform: Windows 10/11 (x64)" />
  <img src="https://img.shields.io/badge/Language-Rust%202024-DEA584?style=flat-square&logo=rust&logoColor=black" alt="Language: Rust 2024" />
  <img src="https://img.shields.io/badge/UI-GPUI%20(DirectX%2011)-6C5CE7?style=flat-square" alt="UI: GPUI (DirectX 11)" />
  <img src="https://img.shields.io/badge/Binary%20Size-~33.5%20MB-22B8E6?style=flat-square" alt="Binary Size: ~33.5 MB" />
  <img src="https://img.shields.io/badge/Idle%20RAM-~66%20MB-2ECC71?style=flat-square" alt="Idle RAM: ~66 MB" />
  <img src="https://img.shields.io/badge/Databases-MySQL%20%7C%20MariaDB%20%7C%20PostgreSQL-E67E22?style=flat-square" alt="Databases: MySQL | MariaDB | PostgreSQL" />
  <img src="https://img.shields.io/badge/License-MIT%20%2F%20Apache--2.0-34495E?style=flat-square" alt="License: MIT / Apache-2.0" />
</p>

<p>
  <a href="#quick-start">
    <img src="https://img.shields.io/badge/Quick%20Start-Get%20Started-22B8E6?style=for-the-badge" alt="Quick Start" />
  </a>
  &nbsp;&nbsp;
  <a href="#build-from-source">
    <img src="https://img.shields.io/badge/Build%20from%20Source-Rust%202024-2ECC71?style=for-the-badge&logo=rust&logoColor=white" alt="Build from Source" />
  </a>
</p>

<p>
  <sub>Single self-contained native binary • Zero JVM or Electron runtime • <a href="https://github.com/andyzzz2026/rbeaver/releases">View Releases</a></sub>
</p>

</div>

---

## About

**RBeaver** (**R**ust + D**Beaver**) is a fast, lightweight desktop Database IDE inspired by the familiar workflow of **DBeaver**, rebuilt from the ground up in **Rust** and **GPUI** (`gpui-kit` / `gpui-component`, GPU-accelerated via DirectX 11 on Windows).

Instead of bundling a JVM, Eclipse RCP, or Electron/WebView runtime, RBeaver compiles down to a single native executable with pure-Rust database drivers, columnar result buffers, and immediate RAII memory cleanup. It is designed for developers who want DBeaver-like ergonomics with instant startup and a fraction of the RAM footprint — while keeping the scope focused and intentionally lighter than full-featured enterprise tools.

### Key Features

- **Built-in Pure-Rust Drivers & SSH Tunneling**: Connects natively to **MySQL**, **MariaDB**, and **PostgreSQL** (`mysql_async`, `tokio-postgres`, `rustls`) with built-in pure-Rust **SSH Tunneling** (`russh`, password & private key auth) — no JDBC downloads or external runtimes required.
- **Zero UI Thread Blocking**: All database queries, TLS handshakes, SSH tunnels, and local SQLite I/O run on a dedicated background Tokio runtime (`TokioBridge`) with server-side query cancellation (`KILL QUERY` / `CancelToken`).
- **Multi-Tab SQL Editor & Context-Aware IntelliSense**:
  - Clause-aware SQL auto-suggestion (`Ctrl+Space` and `.` trigger) with smart case preservation and single-match instant completion.
  - Scope & forward-alias resolution across `FROM`, `JOIN`, CTEs (`WITH`), and subqueries (e.g., typing `u.` before `FROM users u` still suggests columns of `users`).
  - Lazy, memory-bounded LRU metadata catalog cache shared between the SQL Editor and Data Grid Filter Bar.
- **Memory-Optimized Virtualized Data Grid**:
  - Stores query results in compact columnar buffers (`ColumnBuffer` with typed `Vec` and `CompactString`) instead of `Vec<Vec<String>>`.
  - Default **200-row** streaming pagination to prevent accidental OOM on huge tables.
  - Server-side column sorting, SQL filter bar, **Value Inspector** side panel, data export, and inline cell editing.
- **Production Safety First**:
  - Per-connection **Read-Only** guard and **Environment Tags** (`Local`, `Dev`, `Staging`, `Production`).
  - Mandatory **SQL Preview** dialog before executing any grid edit (`UPDATE`/`INSERT`/`DELETE`) or schema change (`ALTER TABLE`/`CREATE INDEX`).
  - Passwords and SSH credentials are stored exclusively in the **OS Keyring** (Windows Credential Manager), never as plaintext in SQLite.
- **Visual Table Detail Designer & Transactions**: Inspect database objects, edit columns/indexes with DDL SQL Preview, run **Explain Plan**, and control transactions (`Auto-Commit`, `Commit`, `Rollback`).
- **Extensible External Driver Architecture**: Includes a JSON-RPC external driver foundation ([`docs/EXTERNAL_DRIVERS.md`](docs/EXTERNAL_DRIVERS.md)) for future out-of-process drivers (**MSSQL**, **Oracle**, **ClickHouse**, **DuckDB**) without bloating the core binary.

---

## Benchmarks vs DBeaver

Measured on the same system (**Windows 11 Pro**, CPU **AMD Ryzen 7 PRO 5850U**, 16 GB RAM) comparing the release build of **RBeaver** (`target\release\rbeaver.exe`) against **DBeaver `26.2.5.2`** (`%LOCALAPPDATA%\DBeaver\dbeaver.exe`) at cold launch and idle main window state (no active queries):

| Metric | RBeaver `v0.1.0` | DBeaver `26.2.5.2` | Difference / Notes |
| :--- | :---: | :---: | :--- |
| **Disk Footprint / Install Size** | **33.50 MB** (`1` file) | 322.76 MB (`2,804` files) | **~9.6x smaller** (~90% less disk space) |
| **Cold Startup (to main window)** | **233 ms** (`~0.23 s`) | 15,800 ms (`~15.8 s`) | **~68x faster** *(DBeaver splash at ~1.36 s)* |
| **Idle RAM (Working Set)** | **66.12 MB** | 353.98 MB | **~5.4x lighter** (~81% less RAM) |
| **Idle RAM (Private Bytes)** | **59.25 MB** | 392.96 MB | **~6.6x lighter** (~85% less private memory) |
| **OS Handles** | **424** | 1,486 | **~3.5x fewer** |
| **OS Threads** | **45** | 97 | **~2.2x fewer** |
| **Runtime & UI Stack** | **Native Rust + GPUI (DX11)** | Eclipse RCP + Bundled JVM | No JVM, no GC pauses |

> **Note**: RBeaver's ~66 MB idle Working Set includes the DirectX 11 GPU rendering baseline from GPUI and `mimalloc` heap allocator. In the included columnar memory benchmark (`cargo run --release -p rbeaver-core --example memory_bench`), holding **50,000 rows** across 5 tabs plus 40 cached tables adds only **+7.91 MB** of RAM (~87% reclaimed immediately on tab close). Exact numbers vary slightly depending on GPU drivers, cached workspace tabs, and OS state.

### Verify on your own machine

You can run the following PowerShell script to measure disk footprint, startup time, and idle resource usage on your own machine:

```powershell
# Check disk footprint
$rb = Get-Item ".\target\release\rbeaver.exe"
$db = Get-ChildItem "$env:LOCALAPPDATA\DBeaver" -File -Recurse | Measure-Object -Property Length -Sum
[PSCustomObject]@{ App = 'RBeaver'; Files = 1; Size_MB = [math]::Round($rb.Length / 1MB, 2) },
[PSCustomObject]@{ App = 'DBeaver'; Files = $db.Count; Size_MB = [math]::Round($db.Sum / 1MB, 2) } |
    Format-Table -AutoSize

# Check RAM, Handles, and Threads while both apps are open
Get-Process -Name rbeaver, dbeaver -ErrorAction SilentlyContinue |
    Select-Object Name,
        @{N='WS_MB';E={[math]::Round($_.WorkingSet64 / 1MB, 2)}},
        @{N='Private_MB';E={[math]::Round($_.PrivateMemorySize64 / 1MB, 2)}},
        Handles,
        @{N='Threads';E={$_.Threads.Count}} |
    Format-Table -AutoSize
```

---

## Feature Comparison: RBeaver vs DBeaver

RBeaver is **intentionally lighter and simpler** than DBeaver. It focuses on doing everyday SQL querying, browsing, and safe data/schema editing fast — without trying to replicate DBeaver's entire multi-hundred-plugin ecosystem:

| Capability | RBeaver `v0.1.0` | DBeaver Community | Notes / Trade-offs |
| :--- | :---: | :---: | :--- |
| **Resource Usage & Startup Speed** | **Ultra-light (~66 MB RAM, <0.3 s)** | Heavy (~350+ MB RAM, ~15 s) | RBeaver wins heavily on speed & memory |
| **Distribution** | **Single portable `.exe` (33.5 MB)** | Installer / ~323 MB folder + JVM | Zero external runtime dependencies |
| **Built-in Databases** | MySQL, MariaDB, PostgreSQL | **80+ databases** (via JDBC) | DBeaver supports far more engines out of the box |
| **SQL Editor & Auto-Complete** | Context-aware & forward-alias | Full-featured + templates/macros | Both cover daily SQL workflows well |
| **Data Grid, Filter & Inline Edit** | Virtualized (200-row default) + SQL Preview | Full grid + grouping, calc, spatial viewer | DBeaver has more specialized viewers |
| **SSH Tunneling & TLS** | Built-in pure-Rust (`russh` / `rustls`) | Built-in (JSch / SSHJ) | Both support password & private key auth |
| **Production Safety Guards** | Read-Only + Env Tags + mandatory SQL Preview | Connection types + confirmation dialogs | Built into RBeaver's core workflow |
| **ER Diagrams (ERD)** | Not included | **Built-in** | Use DBeaver for visual schema diagrams |
| **Data Transfer / Migration Wizard** | Basic export only | **Full import/export & DB-to-DB wizard** | DBeaver is far stronger for ETL/migrations |
| **Mock Data, Git, Extensions** | Not included | **Rich Eclipse plugin ecosystem** | DBeaver covers enterprise & power-user tooling |

- **Choose RBeaver** when you work primarily with **MySQL / MariaDB / PostgreSQL** and want a snappy, native, low-RAM tool that opens instantly alongside your IDE and browser.
- **Choose DBeaver** when you need **wide database coverage** (Oracle, MSSQL, SQLite, ClickHouse, Snowflake, NoSQL, etc.), **ER diagrams**, **complex data transfer wizards**, or **enterprise plugins**.

---

## Quick Start

1. Build or download `rbeaver.exe` and launch it directly — no installation or JVM setup required.
2. Click **New Connection** to configure a **MySQL**, **MariaDB**, or **PostgreSQL** connection (with optional **TLS**, **SSH Tunnel**, **Read-Only**, and **Environment Tag**).
3. Useful keyboard shortcuts:
   - **`Ctrl + Space`** — Trigger context-aware SQL auto-complete (SQL Editor & Grid Filter Bar)
   - **`Ctrl + Shift + Enter`** — Execute query in a new result tab
   - **`Alt + X`** — Execute full SQL script
   - **`Ctrl + Shift + E`** — Run Explain Plan
   - **`Ctrl + Shift + F`** — Format SQL
   - **`Ctrl + .`** — Cancel running query
   - **`F5`** — Refresh Data Grid / **`F2`** — Start inline cell edit
4. Local data (connection profiles without secrets, query history, saved scripts) is stored in SQLite at:
   ```text
   %LOCALAPPDATA%\rbeaver\RBeaver\data\rbeaver.db
   ```
   Passwords and SSH secrets are stored securely in your **OS Keyring** (Windows Credential Manager).

---

## Build from Source

### System Requirements

- Operating System: **Windows 10 / 11 (64-bit)** *(codebase is cross-platform Rust, currently verified primarily on Windows)*.

### Step 1: Install Required Tools

1. **Git** — Download from [git-scm.com](https://git-scm.com/) or install via `winget`:
   ```powershell
   winget install Git.Git
   ```

2. **Visual Studio Build Tools (C++ Build Tools + Windows 10/11 SDK)** — Required for the MSVC linker (`link.exe`) and `rc.exe` (used by `winresource` to embed the icon and version metadata into `rbeaver.exe`):
   ```powershell
   winget install Microsoft.VisualStudio.2022.BuildTools --override "--quiet --wait --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
   ```

3. **Rust Toolchain (`rustup`, `rustc`, `cargo`) version `>= 1.85`** — Required for Rust `edition = "2024"`:
   ```powershell
   winget install Rustlang.Rustup
   ```
   Reopen your terminal and verify:
   ```powershell
   rustc --version
   cargo --version
   ```

4. **Core Crate Dependencies** (fetched and statically linked automatically by `cargo` — **no external C/C++ libraries or DLL installers needed**):
   - `gpui-kit` (`=1.2.0`): Native GPU-accelerated UI stack (`gpui`, `gpui-component`, `tree-sitter-sql`).
   - `tokio` (`1`), `mysql_async`, `tokio-postgres`, `rustls`, `russh`: Async runtime, pure-Rust DB drivers, TLS, and SSH tunneling.
   - `rusqlite` (`bundled`), `keyring`, `compact_str`, `mimalloc`: Local SQLite storage, OS Keyring secrets, compact columnar buffers, and fast memory allocation.

### Step 2: Clone, Test, and Build Release

```powershell
git clone https://github.com/andyzzz2026/rbeaver.git
cd rbeaver

# Run workspace checks and tests
cargo check --workspace
cargo test --workspace

# Build optimized Release binary (opt-level="s", fat LTO, strip="symbols", panic="abort")
cargo build --release -p rbeaver-app
```

### Step 3: Run the Compiled Binary

```powershell
.\target\release\rbeaver.exe
```

---

## Project Structure

| Path | Role |
| :--- | :--- |
| `crates/rbeaver-core/` | Core domain traits (`DatabaseDriver`, `DatabaseSession`), `ConnectionConfig`, columnar `ColumnBuffer`/`ResultBatch`, SQL/DDL helpers, pure-Rust SQL completion engine, `russh` SSH tunnel, and external driver plugin foundation. |
| `crates/rbeaver-storage/` | Local SQLite persistence (connections, query history, saved scripts) and OS Keyring secret management. |
| `crates/rbeaver-driver-mysql/` | Pure-Rust MySQL & MariaDB driver built on `mysql_async`. |
| `crates/rbeaver-driver-postgres/` | Pure-Rust PostgreSQL driver built on `tokio-postgres` + `rustls`. |
| `crates/rbeaver-app/` | Native desktop IDE built with GPUI + `gpui-component`, `TokioBridge`, SQL Editor, Virtualized Data Grid, Table Designer, Value Inspector, and Explain View. |
| `docs/ARCHITECTURE.md` | Crate boundaries, threading invariants, SQL completion design, and memory optimization rules. |
| `docs/ROADMAP.md` | Completed v0.1 milestones and upcoming plans. |
| `docs/EXTERNAL_DRIVERS.md` | Specification for out-of-process external drivers (`mssql`, `oracle`, `clickhouse`, `duckdb`). |
| `docs/RELEASE.md` | Windows release build, packaging, and memory benchmark guide. |

---

## License

Dual-licensed under **MIT** or **Apache-2.0** (see `Cargo.toml`).
