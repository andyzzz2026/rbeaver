# AGENTS.md — RBeaver AI Agent Working Protocol

Welcome to **RBeaver** (`d:\projects\rbeaver`), a lightweight, memory-optimized, native desktop Database IDE built in **Rust + GPUI (`gpui-kit` / `gpui-component`)**, inspired by DBeaver.

## Mandatory Session Startup Checklist (Read Before Coding!)

Every new AI chat session MUST follow this exact context-loading protocol to preserve continuity across sessions without blowing up the context window:

1. **Read `docs/ROADMAP.md`** to identify the current active phase and verify all prerequisite phases are marked `DONE`.
2. **Read `docs/ARCHITECTURE.md`** to align with crate boundaries, core traits, GPUI + Tokio threading rules, and memory-optimization invariants.
3. **Read the `## Completion Summary` section** of the most recently completed phase (`docs/phases/phase-XX-*.md`) to absorb exact handover notes, verified APIs, and any gotchas.
4. **Read the full spec** of the target phase (`docs/phases/phase-YY-*.md`).

## Strict Single-Phase Execution Rule

- **Execute ONLY ONE phase per session** unless the user explicitly asks to combine two phases.
- Stay strictly within the scope and deliverables of the active phase. Do not prematurely build features assigned to later phases.
- Never silently change pinned GPUI versions or violate the architecture invariants in `docs/ARCHITECTURE.md` without noting why in the phase summary.

## Engineering Invariants (Never Violate)

1. **Zero UI Thread Blocking:** Never run DB queries, TCP/TLS handshakes, SSH tunnel I/O, or SQLite disk I/O on the GPUI main thread. Always dispatch through the dedicated background Tokio runtime bridge.
2. **Memory-First Design:**
   - Default query fetch limit is **200 rows** (streaming/paginated). Never eagerly `fetch_all()` unbounded tables.
   - Store query results in columnar/compact buffers (`ColumnBuffer` with `CompactString` / typed `Vec`), never `Vec<Vec<String>>`.
   - Use virtualized lists/tables for rendering grids and trees.
   - Lazy-load Database Navigator tree nodes only on expand.
3. **Production Safety First:**
   - Always honor `read_only` mode on connections before sending DML/DDL to the database.
   - Any grid edit (`Save`) or table schema modification (`ALTER TABLE` / `CREATE INDEX`) MUST show a **SQL Preview** before executing.
4. **Cross-Platform Code, Windows-First Verification:**
   - Keep code portable (avoid unnecessary Windows-only APIs outside platform cfg blocks), and always verify `cargo check --workspace`, `cargo test --workspace`, and `cargo build` on Windows before closing a phase.

## Mandatory Phase Closeout Checklist

Before finishing a phase, you MUST:
1. Run all verification commands listed in the phase spec and confirm they pass.
2. Update `docs/ROADMAP.md`: change the phase status to `DONE` and record the completion date.
3. Fill in the `## Completion Summary` section at the bottom of `docs/phases/phase-XX-*.md` with:
   - Status (`DONE`) and Date
   - Files created / modified
   - Key technical decisions & API details worth knowing
   - Verification results (exact commands run and outcomes)
   - Handover notes & gotchas for the next phase
4. Provide the user a short, ready-to-paste prompt to start the next phase in a fresh chat session.
