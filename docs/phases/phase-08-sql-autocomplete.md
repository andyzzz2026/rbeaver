# Phase 08 — SQL Auto-Suggestion & IntelliSense Engine (DBeaver + DataGrip Style)

- **Status:** `DONE`
- **Completed:** 2026-12-28
- **Prerequisites:** Phase 07 (`DONE`)
- **Target Scope:** Build a fast, memory-efficient, context- and dialect-aware SQL Auto-Suggestion engine modeled after DBeaver and JetBrains DataGrip, supporting `Ctrl+Space` (with single-match instant auto-complete and multi-match ranked dropdown), dot-triggered object/column completion, alias/CTE resolution, and dialect-specific completions for MySQL, MariaDB, and PostgreSQL.

## Deliverables

1. **Lazy Metadata Catalog Cache (`crates/rbeaver-core/src/catalog_cache.rs`):**
   - Per-connection, memory-bounded LRU cache for:
     - Databases / Schemas
     - Tables & Views per database/schema (fetched lazily on first reference, e.g. `select * from seeker.<Ctrl+Space>`)
     - Columns per table (name, type, PK flag, nullable) + Foreign Keys (for smart `JOIN ... ON` suggestions)
     - Optional cached catalog functions (e.g. PostgreSQL `pg_proc` extensions like `ST_*`, loaded lazily with cap).
   - Automatic invalidation when user refreshes a node in Navigator or persists DDL in Table Designer.
2. **Dialect Dictionary Registry (`crates/rbeaver-core/src/completion/dialects.rs`):**
   - Structured dictionaries per `EngineKind` (`MySql`, `MariaDb`, `PostgreSql`):
     - **Shared ANSI SQL:** Core clauses (`SELECT`, `FROM`, `WHERE`, `JOIN`, `LEFT JOIN`, `INNER JOIN`, `RIGHT JOIN`, `CROSS JOIN`, `GROUP BY`, `HAVING`, `ORDER BY`, `LIMIT`, `OFFSET`, `UNION`, `UNION ALL`, `WITH`, `DISTINCT`, `CASE WHEN ... THEN ... ELSE ... END`, `EXISTS`, `IN`, `BETWEEN`, `LIKE`, `IS NULL`, `IS NOT NULL`), Aggregates (`COUNT()`, `SUM()`, `AVG()`, `MIN()`, `MAX()`), Window functions (`ROW_NUMBER()`, `RANK()`, `DENSE_RANK()`, `LAG()`, `LEAD()`, `FIRST_VALUE()`, `LAST_VALUE()`, `OVER()`).
     - **MySQL & MariaDB specific:**
       - Clauses/Keywords: `STRAIGHT_JOIN`, `ON DUPLICATE KEY UPDATE`, `FORCE INDEX`, `USE INDEX`, `IGNORE`, `SHOW TABLES`, `SHOW DATABASES`, `SHOW CREATE TABLE`, `SHOW PROCESSLIST`, `EXPLAIN FORMAT=JSON`, `AUTO_INCREMENT`, `ENGINE=InnoDB`, `RETURNING` *(MariaDB)*.
       - Built-in functions: `IFNULL()`, `IF()`, `GROUP_CONCAT()`, `JSON_EXTRACT()`, `JSON_UNQUOTE()`, `JSON_OBJECT()`, `JSON_ARRAY()`, `JSON_CONTAINS()`, `DATE_FORMAT()`, `STR_TO_DATE()`, `NOW()`, `CURDATE()`, `UNIX_TIMESTAMP()`, `FROM_UNIXTIME()`, `DATEDIFF()`, `TIMESTAMPDIFF()`, `CONCAT_WS()`, `SUBSTRING_INDEX()`, `FIND_IN_SET()`, `REGEXP_LIKE()`, `UUID()`, `MD5()`, `SHA2()`.
       - Identifier quoting: backticks `` ` `` and `database.table` namespace.
     - **PostgreSQL specific:**
       - Clauses/Keywords: `ILIKE`, `RETURNING`, `ON CONFLICT (...) DO UPDATE SET`, `ON CONFLICT DO NOTHING`, `DISTINCT ON (...)`, `LATERAL`, `FILTER (WHERE ...)`, `EXPLAIN (ANALYZE, BUFFERS)`, `FETCH FIRST`, `USING`, `::` type casts (`::text`, `::int`, `::bigint`, `::numeric`, `::boolean`, `::jsonb`, `::timestamptz`, `::uuid`).
       - Built-in functions: `COALESCE()`, `NULLIF()`, `STRING_AGG()`, `ARRAY_AGG()`, `JSONB_AGG()`, `JSONB_BUILD_OBJECT()`, `JSONB_EXTRACT_PATH_TEXT()`, `JSONB_ARRAY_ELEMENTS()`, `TO_CHAR()`, `TO_TIMESTAMP()`, `DATE_TRUNC()`, `AGE()`, `EXTRACT()`, `NOW()`, `CURRENT_TIMESTAMP`, `REGEXP_REPLACE()`, `REGEXP_MATCHES()`, `UNNEST()`, `GENERATE_SERIES()`, `FORMAT()`, `PG_SIZE_PRETTY()`, `PG_TOTAL_RELATION_SIZE()`, `GEN_RANDOM_UUID()`, `CONVERT_FROM()`, `FORMAT_TYPE()`.
       - Identifier quoting: double-quotes `"` and `schema.table` namespace (default `public` / `search_path`).
3. **Fault-Tolerant SQL Context, Scope & Ranking Engine (`crates/rbeaver-core/src/completion/`):**
   - Works accurately on **incomplete / in-progress SQL** around the cursor inside the active statement.
   - Supported completion scenarios:
     1. **Keyword & Clause Completion:**
        - `SELE<Ctrl+Space>` → single match → instantly completes `SELECT`.
        - `select * fr<Ctrl+Space>` → ranks `from` (#1, Keyword) above substring-matched functions (`convert_from()`, `first_value()`, `floor()`, `format()`...).
     2. **Table & Database/Schema Completion:**
        - `select * from <Ctrl+Space>` → lists tables/views of the active DB/schema first, followed by databases/schemas.
        - `select * from seeker.<Ctrl+Space>` (MySQL/MariaDB) or `select * from public.<Ctrl+Space>` (PostgreSQL) → lists tables & views inside `seeker`/`public` (lazily fetching if not cached yet).
     3. **Qualified Column & Forward Alias Resolution:**
        - `select * from users where users.<Ctrl+Space>` → lists columns of `users` (`id`, `email`, `name`, `password`, etc.) with data type & PK indicator.
        - `select rr.<Ctrl+Space> from seeker.resume_revision rr` → resolves forward alias `rr` even though `FROM` appears *after* the cursor!
        - Supports CTEs (`WITH active_users AS (SELECT id, email FROM users) SELECT active_users.<Ctrl+Space> FROM active_users`) and aliased subqueries.
     4. **Unqualified Column Completion:**
        - Inside `SELECT`, `WHERE`, `GROUP BY`, `ORDER BY`, `HAVING`, `INSERT INTO tbl (<Ctrl+Space>)`, `UPDATE tbl SET <Ctrl+Space>` → suggests columns of in-scope tables directly alongside operators/functions.
     5. **Smart `JOIN ... ON` Suggestions (DataGrip-inspired):**
        - After `JOIN orders o ON <Ctrl+Space>`, uses cached Foreign Key metadata (and naming convention fallback `o.user_id = u.id`) to suggest complete join predicates at top rank.
     6. **Smart Case Preservation:**
        - Mirrors the user's typed casing for SQL keywords (`SELE` → `SELECT`; `select * fr` → `from`), with a user preference toggle (`Match Typed Case` [default] / `UPPERCASE` / `lowercase`).
   - **Fuzzy & Multi-Factor Ranking:**
     - Priority order: Context-exact match > Prefix match > Snake/Camel initials (e.g. `rr` → `resume_revision`, `ca` → `created_at`) > Substring match.
     - Tie-breaking by category relevance for the current SQL clause.
4. **GPUI Editor & Filter Bar Integration (`crates/rbeaver-app`):**
   - Implement `gpui_kit::component::input::CompletionProvider` wired to `EditorState` (Phase 04) and the Result Grid SQL Filter Bar (Phase 05).
   - **Keybindings & Triggers:**
     - `Ctrl+Space` (`ShowCompletions`): explicit trigger anywhere.
     - Auto-trigger on `.` (after table/alias/database/schema) and `::` (PostgreSQL cast).
     - **Single-Match Instant Auto-Complete:** If explicit `Ctrl+Space` returns exactly 1 candidate, directly apply its `TextEdit` instead of opening the dropdown menu.
     - If > 1 candidate, display caret-anchored completion popup showing:
       - Kind icon (`Keyword`, `Table`, `View`, `Database/Schema`, `Column` + PK marker, `Function`, `Snippet`)
       - Matched character highlight (`CompletionHighlighter`)
       - Right-aligned / muted detail (`varchar(255) • PK`, `Table (seeker)`, `Builtin function`)
       - Navigation with `↑`/`↓`, accept with `Enter`/`Tab`, dismiss with `Esc`.
   - Bonus `HoverProvider` hook (optional lightweight pass): hovering a table/column identifier shows its cached type/definition.

## Acceptance Criteria & Verification

- [x] `cargo test -p rbeaver-core` passes with extensive unit tests covering all completion scenarios:
  - Single-match `SELE` → `SELECT` (auto-complete candidate count == 1)
  - `select * fr` → `from` ranked #1 before `convert_from()` / `first_value()` / `floor()`
  - `select * from ` → active DB tables + databases
  - `select * from seeker.` → only tables/views in `seeker`
  - `select * from users where users.` → exact columns of `users`
  - Forward alias `select rr. from seeker.resume_revision rr` → columns of `resume_revision`
  - CTE `WITH cte AS (SELECT id FROM users) SELECT cte.` → `id`
  - Smart JOIN ON foreign key suggestion
  - Dialect isolation (PostgreSQL suggests `ILIKE`/`STRING_AGG`/`::jsonb`; MySQL suggests `IFNULL`/`GROUP_CONCAT`/`ON DUPLICATE KEY UPDATE`)
  - Smart case preservation (`SELE` → `SELECT`, `fr` → `from`).
- [x] `cargo build -p rbeaver-app` passes with 0 warnings/errors.
- [x] Manual UI check: `Ctrl+Space` auto-completes single matches immediately, shows ranked popup for multi-matches, works after `.` with lazy fetch, and works inside the Data Grid SQL Filter Bar.

---

## Completion Summary

- **Status:** `DONE` (2026-12-28)
- **Toolchain verified:** `rustc 1.100.1` / `cargo 1.100.1` on Windows.

### Files Created / Modified
- **Workspace root:**
  - `Cargo.toml` (added `lsp-types = "0.97"` to `[workspace.dependencies]`, matching the version already pinned in `Cargo.lock` by `gpui-kit`)
- **`crates/rbeaver-core`:**
  - `src/catalog_cache.rs` (new pure-Rust per-connection lazy LRU metadata cache: `CatalogLruLimits`, `CachedObjectKind`, `ConnectionCatalog`, `MetadataCatalogCache`, `normalize_catalog_key` with deterministic LRU eviction for databases, tables/views, columns, foreign keys, and capped routines/extension functions, plus connection/database/table invalidation)
  - `src/completion/dialects.rs` (new dialect registry for `MySql`, `MariaDb`, and `PostgreSql`: shared ANSI SQL keywords/clauses/aggregates/window functions, MySQL/MariaDB-specific clauses & functions, PostgreSQL-specific clauses/functions/`::` cast types, and `quote_identifier_if_needed`)
  - `src/completion/analyzer.rs` (new fault-tolerant SQL lexer, statement isolation, string/comment suppression, `SqlContext` classifier, forward-looking `QueryScope` resolver for tables, aliases, CTEs, and aliased subqueries, plus dominant keyword case detection)
  - `src/completion/mod.rs` (new ranking & completion engine: `CompletionKind`, `KeywordCaseMode`, `FilterColumnHint`, `CompletionRequest`, `CompletionCandidate`, `CompletionResult`, `LazyFetchHint`, `HoverInfo`, `complete_sql`, `hover_sql`, `format_keyword_case`, `fuzzy_match_score`, and DataGrip-style smart `JOIN ... ON` FK + naming-convention suggestions)
  - `src/lib.rs` (exported `catalog_cache` and `completion` modules and public types/functions)
  - `tests/completion_tests.rs` (new 12-test integration suite covering every Phase 08 completion scenario, dialect isolation, smart case preservation, snake_case initials, Filter Bar mode, lazy fetch hints, hover resolution, and LRU cache eviction/invalidation)
- **`crates/rbeaver-app`:**
  - `Cargo.toml` (added `lsp-types.workspace = true`)
  - `src/completion_provider.rs` (new `SqlCompletionProvider` implementing `gpui_kit::component::input::CompletionProvider` and `HoverProvider` with non-blocking `TokioBridge` lazy metadata fetch, dot/cast auto-trigger, and `trigger_smart_autocomplete` for single-match instant `Ctrl+Space` replacement vs. caret-anchored ranked popup)
  - `src/state.rs` (added `catalog_cache: Arc<RwLock<MetadataCatalogCache>>`, `completion_case_mode: KeywordCaseMode`, seeding on connect, invalidation on disconnect/delete/DDL `SchemaMetadataChanged`, `invalidate_database_cache`, and `set_completion_case_mode`)
  - `src/navigator.rs` (opportunistically seeds `catalog_cache` when databases/tables/columns load, and invalidates `catalog_cache` on connection/database/table refresh)
  - `src/sql_editor.rs` (wired `SqlCompletionProvider`, `HoverProvider`, `highlight_characters`, `Ctrl+Space` `TriggerAutocomplete` keybinding, live connection/database/case-mode binding sync, and top-bar keyword case-mode selector `Aa`/`AA`/`aa`)
  - `src/data_grid.rs` (upgraded SQL Filter Bar to SQL-highlighted `EditorState` with `SqlCompletionProvider` in `filter_mode` seeded from `ResultBatch::columns`, `Ctrl+Space` `TriggerFilterAutocomplete`, and Enter-to-apply filter when completion menu is closed)
  - `src/main.rs` (declared `mod completion_provider;`)

### Key Technical Decisions & API Details
1. **100% Pure-Rust Core IntelliSense:**
   - All SQL lexing, context classification, forward alias/CTE/subquery resolution, dialect dictionaries, smart `JOIN ... ON` FK matching, fuzzy scoring, and LRU caching live in `rbeaver-core` with zero GPUI or `lsp-types` dependencies, enabling instant (< 1ms) execution and deterministic unit testing.
2. **Non-Blocking Lazy Fetch via `LazyFetchHint` + `TokioBridge`:**
   - `complete_sql()` never performs I/O; when referenced metadata (e.g. `seeker.` tables or `rr.` columns) is absent from `MetadataCatalogCache`, it returns `LazyFetchHint`s. `SqlCompletionProvider` fetches only those missing items asynchronously on `TokioBridge`, caches them under `RwLock`, and re-evaluates `complete_sql()` cleanly off the UI thread.
3. **Single-Match Instant Auto-Complete + Filter Bar Parity:**
   - Explicit `Ctrl+Space` runs `trigger_smart_autocomplete`: if exactly 1 candidate matches (e.g. `SELE` → `SELECT`), it applies the `TextEdit` directly via `EditorState::apply_lsp_edits` without opening a popup; for > 1 matches, it invokes `EditorState::show_completions`.
   - Upgrading the Data Grid Filter Bar to single-line `EditorState` lets it share the exact same `SqlCompletionProvider` and caret-anchored `CompletionMenu`, while stripping `\n` on `InputEvent::Change` so pressing `Enter` accepts a completion when the menu is open or applies the filter when closed.

### Verification Results
- `cargo check --workspace` → **PASS** (0 errors, 0 warnings)
- `cargo test --workspace` → **PASS** (64 passed, 0 failed, 2 ignored live DB tests: 15 in `rbeaver-app`, 36 in `rbeaver-core` [including 12 in `completion_tests`], 3 in `rbeaver-driver-mysql`, 4 in `rbeaver-driver-postgres`, 6 in `rbeaver-storage`)
- `cargo build` → **PASS** (0 errors, 0 warnings)

### Handover Notes for Phase 09
- `AppState` already tracks `auto_commit`, `commit()`, and `rollback()`, and `SqlEditorPanel` / `DataGridView` already enforce `read_only` guards and `EnvironmentTag` badges; Phase 09 can build directly on these for Manual Transaction UI controls, Production Safety Guards (e.g. un-filtered `DELETE`/`UPDATE` confirmation), and Visual/Tree `EXPLAIN` Plan viewer.
- Remember to keep `rbeaver-core` pure-Rust for any EXPLAIN JSON/plan tree parsing and dangerous-SQL detection so they remain 100% unit-testable in `cargo test --workspace`.
