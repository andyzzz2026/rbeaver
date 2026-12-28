# External Driver Plugin Foundation (`rbeaver-core::external_driver`)

RBeaver uses a **Hybrid Driver Model** to keep the core desktop binary tiny, fast, and memory-efficient:

- **Built-in Pure-Rust Drivers:** MySQL/MariaDB (`mysql_async`) and PostgreSQL (`tokio-postgres`) compile directly into RBeaver (~3–5 MB overhead, zero external runtime dependencies).
- **On-Demand External Drivers:** Heavy or specialized engines (**Microsoft SQL Server**, **Oracle**, **ClickHouse**, **DuckDB**, etc.) run out-of-process and plug into the exact same [`DatabaseDriver`](../crates/rbeaver-core/src/driver.rs) and [`DatabaseSession`](../crates/rbeaver-core/src/driver.rs) traits through [`ExternalDriverAdapter`](../crates/rbeaver-core/src/external_driver.rs) and [`ExternalSessionAdapter`](../crates/rbeaver-core/src/external_driver.rs).

---

## 1. Driver Registry Schema (`drivers.json`)

See [`docs/drivers.example.json`](drivers.example.json) for a full example manifest covering `mssql`, `oracle`, `clickhouse`, and `duckdb`.

| Field | Type | Description |
| :--- | :--- | :--- |
| `schema_version` | `u32` | Manifest version (`1`). |
| `drivers[].id` | `string` | Unique plugin identifier (e.g., `rbeaver-driver-duckdb`). |
| `drivers[].name` | `string` | Display label shown in the connection dialog. |
| `drivers[].engine_id` | `string` | Canonical engine slug (`mssql`, `oracle`, `clickhouse`, `duckdb`). |
| `drivers[].version` | `string` | Semantic version used to resolve `<drivers_dir>/<id>/<version>/<executable>`. |
| `drivers[].dialect_compat` | `EngineKind` | Built-in dialect (`my_sql`, `maria_db`, `postgre_sql`) used for quoting and completion fallback. |
| `drivers[].transport` | `ExternalTransportKind` | `stdio_json_rpc`, `adbc_native`, or `arrow_flight_sql`. |
| `drivers[].default_port` | `u16` | Default TCP port (`0` for embedded file engines like DuckDB). |
| `drivers[].executable` | `string` | Worker executable filename inside the installed driver folder. |
| `drivers[].args` | `string[]` | CLI arguments passed when spawning the worker. |
| `drivers[].platforms` | `map<target, PlatformDownload>` | Per-target download URL, 64-hex `sha256`, and optional archive format. |
| `drivers[].capabilities` | `DriverCapabilities` | Flags: `supports_transactions`, `supports_cancel`, `supports_explain`, `supports_schemas`, `supports_ssh_tunnel`. |

Load and validate manifests in Rust via `DriverRegistry::from_json_str` / `DriverRegistry::load_from_file` and `registry.validate()`.

---

## 2. Wire Contract: Stdio JSON-RPC 2.0

Each external driver worker reads **one JSON-RPC 2.0 request per line** from `stdin` and writes **one JSON-RPC 2.0 response per line** to `stdout`. Diagnostics may go to `stderr`.

### Lifecycle & Control Methods
| Method | Params | Result |
| :--- | :--- | :--- |
| `driver.test_connection` | `{ config, secrets }` | `{ "server_version": "..." }` |
| `session.connect` | `{ config, secrets }` | `{ "session_id": "...", "server_version": "..." }` |
| `session.ping` | `{ session_id }` | `{}` |
| `session.close` | `{ session_id }` | `{}` |
| `session.active_database` | `{ session_id }` | `string \| null` |
| `session.set_active_database` | `{ session_id, database }` | `{}` |

### Metadata Methods
- `metadata.list_databases` → `DatabaseInfo[]`
- `metadata.list_schemas` → `string[]`
- `metadata.list_tables` → `TableInfo[]`
- `metadata.list_views` → `ViewInfo[]`
- `metadata.list_columns` → `ColumnDefinition[]`
- `metadata.list_indexes` → `IndexInfo[]`
- `metadata.list_database_indexes` → `IndexInfo[]`
- `metadata.list_foreign_keys` → `ForeignKeyInfo[]`
- `metadata.list_check_constraints` → `CheckConstraintInfo[]`
- `metadata.list_triggers` → `TriggerInfo[]`
- `metadata.list_routines` → `RoutineInfo[]`
- `metadata.list_sequences` → `SequenceInfo[]`
- `metadata.list_events` → `EventInfo[]`
- `metadata.database_ddl` → `string`
- `metadata.table_ddl` → `string`

### Query Execution & Columnar Batch Payload
- `query.execute`: `{ session_id, sql, fetch_limit, offset }` → `RpcBatchPayload`
- `query.cancel` *(notification, no `id`)*: `{ session_id }`

`RpcBatchPayload` preserves RBeaver's columnar memory layout on the wire:

```json
{
  "columns": [ { "name": "id", "data_type": "integer", "raw_type_name": "INT", "is_primary_key": true, "nullable": false } ],
  "buffers": [ { "kind": "int", "values": [1, 2, null, 4] } ],
  "row_count": 4,
  "has_more": false,
  "affected_rows": null,
  "execution_time_ms": 12,
  "fetch_time_ms": 1,
  "message": null
}
```

Supported `RpcColumnData` variants: `bool`, `int`, `float`, `text`, `bytes_base64`.

### Transaction Methods
- `tx.set_auto_commit`: `{ session_id, enabled }`
- `tx.commit`: `{ session_id }`
- `tx.rollback`: `{ session_id }`

---

## 3. Future Upgrade Path: Apache ADBC & Arrow Flight SQL

`ExternalDriverAdapter::with_transport_factory` decouples the trait adapter from `StdioJsonRpcTransport`. Heavy analytical engines like **DuckDB** (`adbc_native`) and **ClickHouse** (`arrow_flight_sql`) can plug in high-throughput Arrow IPC transports by implementing `ExternalDriverTransport` without modifying `rbeaver-app`.

## 4. Security Notes

- Passwords and SSH credentials are passed only over the local anonymous stdio pipe during `connect` / `test_connection` and are never written to disk by the registry.
- Future auto-download UI must verify `sha256` against the signed `drivers.json` entry before extracting and executing any binary.
- Child processes are spawned with `kill_on_drop(true)` so closing RBeaver cleanly terminates orphaned driver workers.
