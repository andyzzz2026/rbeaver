# RBeaver Development Roadmap

> **Protocol:** Each phase is sized for **1 focused AI chat session**. Always read `AGENTS.md` and `docs/ARCHITECTURE.md` before starting a phase.

## Progress Tracker

| Phase | Name | Status | Prerequisites | Spec & Summary | Completed |
| :---: | :--- | :---: | :---: | :--- | :---: |
| **00** | Bootstrap, Handover Docs & GPUI Hello Shell | `DONE` | None | [phase-00-bootstrap.md](phases/phase-00-bootstrap.md) | 2026-12-28 |
| **01** | Core Domain, Columnar Buffer & Local Storage | `DONE` | Phase 00 | [phase-01-core-storage.md](phases/phase-01-core-storage.md) | 2026-12-28 |
| **02** | SSH Tunnel + MySQL/MariaDB & PostgreSQL Drivers | `DONE` | Phase 01 | [phase-02-ssh-drivers.md](phases/phase-02-ssh-drivers.md) | 2026-12-28 |
| **03** | App Shell, Connection Modal & Lazy Navigator | `DONE` | Phase 02 | [phase-03-shell-navigator.md](phases/phase-03-shell-navigator.md) | 2026-12-28 |
| **04** | Multi-Tab SQL Editor & Query Execution | `DONE` | Phase 03 | [phase-04-sql-editor.md](phases/phase-04-sql-editor.md) | 2026-12-28 |
| **05** | Virtualized Data Grid, Header Sort, Filter & Export | `DONE` | Phase 04 | [phase-05-data-grid.md](phases/phase-05-data-grid.md) | 2026-12-28 |
| **06** | Value Inspector Panel & Inline Grid Editing (+ SQL Preview) | `DONE` | Phase 05 | [phase-06-value-inline-edit.md](phases/phase-06-value-inline-edit.md) | 2026-12-28 |
| **07** | Database Object Viewer & Table Detail Designer | `DONE` | Phase 06 | [phase-07-table-designer.md](phases/phase-07-table-designer.md) | 2026-12-28 |
| **08** | SQL Auto-Suggestion & IntelliSense Engine (DBeaver + DataGrip Style) | `DONE` | Phase 07 | [phase-08-sql-autocomplete.md](phases/phase-08-sql-autocomplete.md) | 2026-12-28 |
| **09** | Transactions, Production Safety Guards & Explain Plan | `DONE` | Phase 08 | [phase-09-transactions-safety.md](phases/phase-09-transactions-safety.md) | 2026-12-28 |
| **10** | Memory Optimization, Packaging & External Driver Foundation | `DONE` | Phase 09 | [phase-10-perf-packaging-ext.md](phases/phase-10-perf-packaging-ext.md) | 2026-12-28 |

## Quick Copy-Paste Prompt for Starting a New Session

```text
Đọc AGENTS.md, docs/ROADMAP.md, docs/ARCHITECTURE.md, Completion Summary của phase trước và triển khai Phase 0X theo đúng spec trong docs/phases/.
```
