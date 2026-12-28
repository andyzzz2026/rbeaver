# RBeaver Release Packaging Guide (Windows)

This guide documents how to build a self-contained, optimized Windows release binary of **RBeaver** (`rbeaver.exe`) with zero console popup, embedded application icon/metadata, and `mimalloc` global allocator.

## Prerequisites

- Rust toolchain (`rustup`, Edition `2024`, tested with `rustc 1.100.1` MSVC target `x86_64-pc-windows-msvc`).
- Visual Studio Build Tools with Windows SDK (`rc.exe` is used by `winresource` to embed the icon and version metadata).

## Reproducible Release Build Command

```powershell
cargo build --release -p rbeaver-app
```

Output artifact:

```text
target\release\rbeaver.exe
```

## Release Profile Configuration

Defined in the workspace root [`Cargo.toml`](../Cargo.toml):

```toml
[profile.release]
opt-level = 3
lto = "thin"
codegen-units = 1
strip = "symbols"
```

## Windows-Specific Packaging Details

- **No Console Flash:** `#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]` in [`crates/rbeaver-app/src/main.rs`](../crates/rbeaver-app/src/main.rs) hides the console window in release builds while keeping console logging in debug builds.
- **Global Allocator (`mimalloc`):** Enabled on Windows via `#[global_allocator]` to reduce heap fragmentation and accelerate columnar buffer allocations and tab-close reclamation.
- **Application Icon & Version Metadata:** Compiled by [`crates/rbeaver-app/build.rs`](../crates/rbeaver-app/build.rs) using `winresource` and [`crates/rbeaver-app/assets/rbeaver.ico`](../crates/rbeaver-app/assets/rbeaver.ico). Metadata includes `ProductName`, `FileDescription`, `OriginalFilename`, and `LegalCopyright`.
- **Self-Contained Runtime:** Pure-Rust drivers (`mysql_async`, `tokio-postgres`, `rustls`, `russh`), bundled SQLite (`rusqlite` with `bundled`), and GPU rendering via GPUI DirectX 11 mean no JVM, Python, or external DLL installers are required.

## Benchmarking & Verification

Run the memory benchmark harness in release mode:

```powershell
cargo run --release -p rbeaver-core --example memory_bench
```

Measure release binary startup & idle Working Set RAM in PowerShell:

```powershell
$p = Start-Process -FilePath ".\target\release\rbeaver.exe" -PassThru
Start-Sleep -Milliseconds 1500
$p.Refresh()
"{0:N2} MB" -f ($p.WorkingSet64 / 1MB)
Stop-Process -Id $p.Id -Force
```
