//! Core domain types, database traits, columnar result buffers, and SQL/DDL utilities for RBeaver.

pub mod catalog_cache;
pub mod completion;
pub mod config;
pub mod driver;
pub mod edit_buffer;
pub mod error;
pub mod explain;
pub mod export;
pub mod external_driver;
pub mod metadata;
pub mod result;
pub mod safety;
pub mod schema_diff;
pub mod sql;
pub mod sql_gen;
pub mod ssh;
pub mod table_designer;
pub mod transaction;

pub const DEFAULT_FETCH_LIMIT: usize = 200;

pub use catalog_cache::{
    CachedObjectKind, CatalogLruLimits, ConnectionCatalog, MetadataCatalogCache,
    eq_normalized_ident, normalize_catalog_key,
};
pub use completion::{
    AnalyzedQuery, CompletionCandidate, CompletionKind, CompletionRequest, CompletionResult,
    DialectDictionary, FilterColumnHint, HoverInfo, KeywordCaseMode, LazyFetchHint, QueryScope,
    SqlContext, TableBinding, analyze_sql_at_cursor, complete_sql, dictionary_for_engine,
    format_keyword_case, fuzzy_match_score, hover_sql, quote_identifier_if_needed,
};
pub use config::{
    ConnectionConfig, ConnectionSecrets, EngineKind, EnvironmentTag, SshAuthMethod,
    SshTunnelConfig, TlsMode,
};
pub use driver::{DatabaseDriver, DatabaseSession, QueryRequest};
pub use edit_buffer::{
    DisplayRowRef, EditBuffer, EditSummary, EditableTarget, GridEditability,
    MAX_HEX_DUMP_BYTES, MAX_INLINE_BINARY_EDIT_BYTES, ReadOnlyReason,
    UNSUPPORTED_BINARY_FALLBACK_PREFIX, cell_edit_block_reason, check_grid_editability,
    format_cell_value_for_grid, format_hex_dump, looks_like_json, parse_cell_input,
    parse_hex_bytes, try_pretty_json,
};
pub use error::{CoreError, CoreResult};
pub use explain::{
    ExplainNode, ExplainPlan, FlattenedExplainRow, ScanKind, build_explain_sql,
    parse_explain_batch, parse_explain_json,
};
pub use export::{
    ExportFormat, ExportOptions, compute_text_column_widths, export_batch_to_file,
    export_batch_to_writer, format_aligned_text_line, format_aligned_text_separator,
    format_cell_for_grid, format_csv_row, format_number_with_separators, is_numeric_column_type,
};
pub use external_driver::{
    DriverCapabilities, DriverRegistry, DriverRegistryManifest, ExternalDriverAdapter,
    ExternalDriverManifest, ExternalDriverTransport, ExternalSessionAdapter,
    ExternalTransportKind, PlatformDownload, RpcBatchPayload, RpcColumnData, RpcError,
    RpcRequest, RpcResponse, StdioJsonRpcTransport, TransportFactory,
};
pub use metadata::{
    CheckConstraintInfo, ColumnDefinition, DatabaseInfo, EventInfo, ForeignKeyInfo, IndexInfo,
    RoutineInfo, RoutineKind, SequenceInfo, TableInfo, TriggerInfo, ViewInfo,
};
pub use result::{CellValue, ColumnBuffer, ColumnMeta, ColumnType, ResultBatch};
pub use safety::{
    DangerKind, DangerousStatement, detect_dangerous_statement, detect_dangerous_statements,
    requires_safety_confirmation,
};
pub use schema_diff::{
    DdlGenerator, MySqlDdlGenerator, PostgresDdlGenerator, RowDmlOp, SchemaDiffOp,
    generate_ddl_for_engine, generate_dml_for_engine,
};
pub use sql::{
    BoundedQuerySql, GridSortSpec, SortClause, SortDirection, SqlErrorLocation, SqlStatementSpan,
    apply_fetch_limit_if_unbounded, check_read_only, extract_error_location, format_sql,
    infer_result_tab_title, infer_source_table_name, is_mutating_statement,
    requires_pinned_session, rewrite_query_for_grid, rewrite_query_with_filter_and_sort,
    split_statements, statement_at_cursor, transaction_boundary_transition,
};
pub use sql_gen::{
    GenerateSqlKind, SqlGenTarget, generate_fallback_create_table_sql, generate_sql_for_rows,
    quote_sql_ident_smart,
};
pub use ssh::SshTunnel;
pub use table_designer::{
    EffectiveColumn, EffectiveIndex, RowDiffState, SchemaDiffSummary, TableSchemaBuffer,
    combine_data_type_and_length, format_bytes, format_compact_size, split_data_type_and_length,
};
pub use transaction::{TransactionMode, TransactionState};
