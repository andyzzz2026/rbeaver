use rbeaver_core::{
    CatalogLruLimits, ColumnDefinition, CompletionKind, CompletionRequest, ConnectionCatalog,
    DatabaseInfo, EngineKind, FilterColumnHint, ForeignKeyInfo, KeywordCaseMode, LazyFetchHint,
    MetadataCatalogCache, SqlContext, TableInfo, ViewInfo, complete_sql, fuzzy_match_score,
    hover_sql,
};
use uuid::Uuid;

fn col(name: &str, data_type: &str, pk: bool, nullable: bool, pos: u32) -> ColumnDefinition {
    ColumnDefinition {
        name: name.to_string(),
        data_type: data_type.to_string(),
        nullable,
        default_value: None,
        is_primary_key: pk,
        is_auto_increment: pk,
        extra: None,
        comment: None,
        ordinal_position: pos,
    }
}

fn table(schema: &str, name: &str) -> TableInfo {
    TableInfo {
        schema: schema.to_string(),
        name: name.to_string(),
        engine: Some("InnoDB".to_string()),
        auto_increment: None,
        row_estimate: Some(100),
        data_length: None,
        index_length: None,
        collation: None,
        comment: None,
    }
}

fn build_sample_catalog() -> ConnectionCatalog {
    let mut cat = ConnectionCatalog::default();
    cat.set_databases(vec![
        DatabaseInfo {
            name: "app".to_string(),
            charset: None,
            collation: None,
            owner: None,
            size_bytes: None,
        },
        DatabaseInfo {
            name: "seeker".to_string(),
            charset: None,
            collation: None,
            owner: None,
            size_bytes: None,
        },
        DatabaseInfo {
            name: "public".to_string(),
            charset: None,
            collation: None,
            owner: None,
            size_bytes: None,
        },
    ]);

    cat.set_tables("app", vec![table("app", "users"), table("app", "orders")]);
    cat.set_views(
        "app",
        vec![ViewInfo {
            schema: "app".to_string(),
            name: "active_users_view".to_string(),
            definition: None,
            is_materialized: false,
        }],
    );

    cat.set_tables(
        "seeker",
        vec![
            table("seeker", "resume_revision"),
            table("seeker", "candidate_profile"),
        ],
    );
    cat.set_views(
        "seeker",
        vec![ViewInfo {
            schema: "seeker".to_string(),
            name: "published_resumes".to_string(),
            definition: None,
            is_materialized: false,
        }],
    );

    cat.set_columns(
        "app",
        "users",
        vec![
            col("id", "bigint", true, false, 1),
            col("email", "varchar(255)", false, false, 2),
            col("name", "varchar(120)", false, true, 3),
            col("password", "varchar(255)", false, false, 4),
            col("created_at", "timestamp", false, false, 5),
        ],
    );
    cat.set_columns(
        "app",
        "orders",
        vec![
            col("id", "bigint", true, false, 1),
            col("user_id", "bigint", false, false, 2),
            col("total_cents", "bigint", false, false, 3),
            col("status", "varchar(32)", false, false, 4),
        ],
    );
    cat.set_foreign_keys(
        "app",
        "orders",
        vec![ForeignKeyInfo {
            name: "fk_orders_user_id".to_string(),
            table_name: "orders".to_string(),
            columns: vec!["user_id".to_string()],
            referenced_schema: Some("app".to_string()),
            referenced_table: "users".to_string(),
            referenced_columns: vec!["id".to_string()],
            on_update: None,
            on_delete: None,
        }],
    );

    cat.set_columns(
        "seeker",
        "resume_revision",
        vec![
            col("id", "bigint", true, false, 1),
            col("resume_id", "bigint", false, false, 2),
            col("revision_status", "int", false, false, 3),
            col("payload_json", "json", false, true, 4),
        ],
    );

    cat
}

#[test]
fn single_match_sele_completes_select_uppercase() {
    let req = CompletionRequest::new("SELE", 4, EngineKind::PostgreSql);
    let res = complete_sql(&req);

    assert_eq!(res.context, SqlContext::StatementStart);
    assert_eq!(res.items.len(), 1);
    assert_eq!(res.items[0].label, "SELECT");
    assert_eq!(res.items[0].insert_text, "SELECT");
    assert_eq!(res.replace_range, 0..4);
}

#[test]
fn select_star_fr_ranks_from_first_above_functions_and_preserves_lowercase() {
    let sql = "select * fr";
    let req = CompletionRequest::new(sql, sql.len(), EngineKind::PostgreSql);
    let res = complete_sql(&req);

    assert_eq!(res.context, SqlContext::AfterSelectExpr);
    assert!(!res.items.is_empty());
    assert_eq!(res.items[0].label, "from");
    assert_eq!(res.items[0].kind, CompletionKind::Keyword);

    // Ensure PostgreSQL functions like `convert_from()` / `first_value()` / `format()` appear below `from`
    let labels: Vec<&str> = res.items.iter().map(|i| i.label.as_str()).collect();
    let from_pos = labels.iter().position(|&l| l == "from").unwrap();
    if let Some(cf_pos) = labels.iter().position(|&l| l == "convert_from()") {
        assert!(from_pos < cf_pos);
    }
    if let Some(fmt_pos) = labels.iter().position(|&l| l == "format()") {
        assert!(from_pos < fmt_pos);
    }
}

#[test]
fn select_from_lists_active_db_tables_first_then_databases() {
    let cat = build_sample_catalog();
    let sql = "select * from ";
    let mut req = CompletionRequest::new(sql, sql.len(), EngineKind::MySql);
    req.active_database = Some("app");
    req.catalog = Some(&cat);

    let res = complete_sql(&req);
    assert_eq!(res.context, SqlContext::TableReference);

    let labels: Vec<&str> = res.items.iter().map(|i| i.label.as_str()).collect();
    assert!(labels.contains(&"users"));
    assert!(labels.contains(&"orders"));
    assert!(labels.contains(&"active_users_view"));
    assert!(labels.contains(&"seeker"));

    let users_idx = labels.iter().position(|&l| l == "users").unwrap();
    let seeker_idx = labels.iter().position(|&l| l == "seeker").unwrap();
    assert!(
        users_idx < seeker_idx,
        "Active DB tables should rank above databases"
    );
}

#[test]
fn qualified_schema_dot_lists_only_tables_and_views_in_that_schema() {
    let cat = build_sample_catalog();
    let sql = "select * from seeker.";
    let mut req = CompletionRequest::new(sql, sql.len(), EngineKind::MySql);
    req.active_database = Some("app");
    req.catalog = Some(&cat);

    let res = complete_sql(&req);
    let labels: Vec<&str> = res.items.iter().map(|i| i.label.as_str()).collect();

    assert_eq!(labels.len(), 3);
    assert!(labels.contains(&"resume_revision"));
    assert!(labels.contains(&"candidate_profile"));
    assert!(labels.contains(&"published_resumes"));
    assert!(!labels.contains(&"users"));
}

#[test]
fn qualified_table_dot_in_where_lists_exact_columns_with_pk() {
    let cat = build_sample_catalog();
    let sql = "select * from users where users.";
    let mut req = CompletionRequest::new(sql, sql.len(), EngineKind::MySql);
    req.active_database = Some("app");
    req.catalog = Some(&cat);

    let res = complete_sql(&req);
    let labels: Vec<&str> = res.items.iter().map(|i| i.label.as_str()).collect();
    assert!(labels.contains(&"id"));
    assert!(labels.contains(&"email"));
    assert!(labels.contains(&"name"));
    assert!(labels.contains(&"password"));
    assert_eq!(res.items[0].label, "id");
    assert!(res.items[0].is_primary_key);
    assert!(res.items[0].detail.contains("PK"));
}

#[test]
fn forward_alias_resolution_works_before_from_clause() {
    let cat = build_sample_catalog();
    let sql = "select rr. from seeker.resume_revision rr";
    let cursor = "select rr.".len();
    let mut req = CompletionRequest::new(sql, cursor, EngineKind::MySql);
    req.active_database = Some("app");
    req.catalog = Some(&cat);

    let res = complete_sql(&req);
    let labels: Vec<&str> = res.items.iter().map(|i| i.label.as_str()).collect();
    assert!(labels.contains(&"id"));
    assert!(labels.contains(&"resume_id"));
    assert!(labels.contains(&"revision_status"));
    assert!(labels.contains(&"payload_json"));
    assert!(!labels.contains(&"email"));
}

#[test]
fn cte_and_subquery_alias_columns_resolve() {
    let cat = build_sample_catalog();
    let sql = "WITH active_users AS (SELECT id, email FROM users) SELECT active_users. FROM active_users";
    let cursor = "WITH active_users AS (SELECT id, email FROM users) SELECT active_users.".len();
    let mut req = CompletionRequest::new(sql, cursor, EngineKind::PostgreSql);
    req.active_database = Some("app");
    req.catalog = Some(&cat);

    let res = complete_sql(&req);
    let labels: Vec<&str> = res.items.iter().map(|i| i.label.as_str()).collect();
    assert_eq!(labels.len(), 2);
    assert!(labels.contains(&"id"));
    assert!(labels.contains(&"email"));

    let sub_sql = "SELECT sub. FROM (SELECT id AS user_id, total_cents FROM orders) sub";
    let sub_cursor = "SELECT sub.".len();
    let mut sub_req = CompletionRequest::new(sub_sql, sub_cursor, EngineKind::PostgreSql);
    sub_req.active_database = Some("app");
    sub_req.catalog = Some(&cat);
    let sub_res = complete_sql(&sub_req);
    let sub_labels: Vec<&str> = sub_res.items.iter().map(|i| i.label.as_str()).collect();
    assert!(sub_labels.contains(&"user_id"));
    assert!(sub_labels.contains(&"total_cents"));
}

#[test]
fn smart_join_on_suggests_foreign_key_predicate_first() {
    let cat = build_sample_catalog();
    let sql = "SELECT * FROM users u JOIN orders o ON ";
    let mut req = CompletionRequest::new(sql, sql.len(), EngineKind::MySql);
    req.active_database = Some("app");
    req.catalog = Some(&cat);

    let res = complete_sql(&req);
    assert_eq!(res.context, SqlContext::JoinOn);
    assert!(!res.items.is_empty());
    assert_eq!(res.items[0].label, "o.user_id = u.id");
    assert_eq!(res.items[0].kind, CompletionKind::Snippet);
    assert!(res.items[0].detail.contains("fk_orders_user_id"));
}

#[test]
fn dialect_isolation_mysql_vs_postgres() {
    // PostgreSQL suggests ILIKE, STRING_AGG, and ::jsonb
    let pg_where = "SELECT * FROM users WHERE name ili";
    let pg_res = complete_sql(&CompletionRequest::new(
        pg_where,
        pg_where.len(),
        EngineKind::PostgreSql,
    ));
    assert!(
        pg_res
            .items
            .iter()
            .any(|i| i.label.eq_ignore_ascii_case("ILIKE"))
    );

    let pg_fn = "SELECT string_a";
    let pg_fn_res = complete_sql(&CompletionRequest::new(
        pg_fn,
        pg_fn.len(),
        EngineKind::PostgreSql,
    ));
    assert!(
        pg_fn_res
            .items
            .iter()
            .any(|i| i.label.eq_ignore_ascii_case("STRING_AGG()"))
    );
    assert!(
        !pg_fn_res
            .items
            .iter()
            .any(|i| i.label.eq_ignore_ascii_case("GROUP_CONCAT()"))
    );

    let pg_cast = "SELECT payload::js";
    let pg_cast_res = complete_sql(&CompletionRequest::new(
        pg_cast,
        pg_cast.len(),
        EngineKind::PostgreSql,
    ));
    assert_eq!(pg_cast_res.context, SqlContext::TypeCast);
    assert!(pg_cast_res.items.iter().any(|i| i.label == "jsonb"));

    // MySQL suggests IFNULL, GROUP_CONCAT, ON DUPLICATE KEY UPDATE, and NOT ILIKE
    let my_where = "SELECT * FROM users WHERE name ili";
    let my_where_res = complete_sql(&CompletionRequest::new(
        my_where,
        my_where.len(),
        EngineKind::MySql,
    ));
    assert!(
        !my_where_res
            .items
            .iter()
            .any(|i| i.label.eq_ignore_ascii_case("ILIKE"))
    );

    let my_fn = "SELECT ifn";
    let my_fn_res = complete_sql(&CompletionRequest::new(
        my_fn,
        my_fn.len(),
        EngineKind::MySql,
    ));
    assert!(
        my_fn_res
            .items
            .iter()
            .any(|i| i.label.eq_ignore_ascii_case("IFNULL()"))
    );

    let my_gc = "SELECT group_c";
    let my_gc_res = complete_sql(&CompletionRequest::new(
        my_gc,
        my_gc.len(),
        EngineKind::MySql,
    ));
    assert!(
        my_gc_res
            .items
            .iter()
            .any(|i| i.label.eq_ignore_ascii_case("GROUP_CONCAT()"))
    );

    let my_upsert = "INSERT INTO users (id) VALUES (1) ON DUPL";
    let my_upsert_res = complete_sql(&CompletionRequest::new(
        my_upsert,
        my_upsert.len(),
        EngineKind::MySql,
    ));
    assert!(
        my_upsert_res
            .items
            .iter()
            .any(|i| i.label.eq_ignore_ascii_case("ON DUPLICATE KEY UPDATE"))
    );
}

#[test]
fn smart_case_preservation_and_explicit_modes() {
    let mut upper_req = CompletionRequest::new("select * fr", 11, EngineKind::MySql);
    upper_req.case_mode = KeywordCaseMode::Uppercase;
    assert_eq!(complete_sql(&upper_req).items[0].label, "FROM");

    let mut lower_req = CompletionRequest::new("SELE", 4, EngineKind::MySql);
    lower_req.case_mode = KeywordCaseMode::Lowercase;
    assert_eq!(complete_sql(&lower_req).items[0].label, "select");
}

#[test]
fn snake_case_initials_and_filter_bar_mode_and_lazy_hints() {
    // Snake_case initials: `rr` matches `resume_revision`, `ca` matches `created_at`
    assert!(fuzzy_match_score("rr", "resume_revision").is_some());
    assert!(fuzzy_match_score("ca", "created_at").is_some());

    // Filter bar mode suggests grid columns directly
    let grid_cols = vec![
        FilterColumnHint {
            name: "revision_status".to_string(),
            raw_type: "int".to_string(),
            is_primary_key: false,
            nullable: false,
        },
        FilterColumnHint {
            name: "id".to_string(),
            raw_type: "bigint".to_string(),
            is_primary_key: true,
            nullable: false,
        },
    ];
    let mut filter_req = CompletionRequest::new("rev", 3, EngineKind::MySql);
    filter_req.filter_mode = true;
    filter_req.filter_columns = &grid_cols;
    let filter_res = complete_sql(&filter_req);
    assert_eq!(filter_res.items[0].label, "revision_status");

    // Uncached database emits LazyFetchHint::TablesAndViews
    let empty_cat = ConnectionCatalog::default();
    let sql = "SELECT * FROM analytics.";
    let mut lazy_req = CompletionRequest::new(sql, sql.len(), EngineKind::MySql);
    lazy_req.catalog = Some(&empty_cat);
    let lazy_res = complete_sql(&lazy_req);
    assert!(lazy_res.lazy_fetches.contains(&LazyFetchHint::TablesAndViews {
        database: "analytics".to_string()
    }));

    // Hover info resolves forward-aliased column
    let cat = build_sample_catalog();
    let hover_sql_text = "SELECT rr.revision_status FROM seeker.resume_revision rr";
    let hover = hover_sql(
        hover_sql_text,
        "SELECT rr.rev".len(),
        EngineKind::MySql,
        Some("app"),
        Some(&cat),
    )
    .expect("Hover info should resolve");
    assert_eq!(hover.title, "resume_revision.revision_status");
    assert!(hover.markdown.contains("int"));
}

#[test]
fn metadata_catalog_cache_lru_eviction_and_invalidation() {
    let limits = CatalogLruLimits {
        max_databases_cached: 2,
        max_tables_cached: 2,
        max_routines_per_database: 5,
    };
    let mut cache = MetadataCatalogCache::new(limits);
    let conn_id = Uuid::new_v4();
    let cat = cache.get_or_create(conn_id);

    cat.set_tables("db1", vec![table("db1", "t1")]);
    cat.set_tables("db2", vec![table("db2", "t2")]);
    // Touch db1 so db2 becomes LRU
    assert!(cat.touch_tables("db1").is_some());
    cat.set_tables("db3", vec![table("db3", "t3")]);

    assert_eq!(cat.cached_database_count(), 2);
    assert!(cat.has_tables("db1"));
    assert!(cat.has_tables("db3"));
    assert!(!cat.has_tables("db2"), "LRU database db2 should be evicted");

    // Table invalidation
    cat.set_columns("db1", "t1", vec![col("id", "int", true, false, 1)]);
    assert!(cat.has_columns("db1", "t1"));
    cache.invalidate_table(conn_id, "db1", "t1");
    assert!(!cache.get(conn_id).unwrap().has_columns("db1", "t1"));
}
