//! Dialect-specific SQL keyword, clause, function, and type-cast registries
//! for MySQL, MariaDB, and PostgreSQL.

use crate::config::EngineKind;

/// Broad category of a SQL keyword/clause entry used for context-sensitive ranking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeywordRole {
    /// Can begin a top-level statement (`SELECT`, `INSERT`, `UPDATE`, `DELETE`, `WITH`, `SHOW`, `EXPLAIN`, ...).
    StatementStart,
    /// Primary clause expected right after a `SELECT` expression (`FROM`, `AS`, `UNION`, ...).
    AfterSelectExpr,
    /// General query clause (`WHERE`, `GROUP BY`, `HAVING`, `ORDER BY`, `LIMIT`, `OFFSET`, `RETURNING`, ...).
    Clause,
    /// Join clause keyword (`JOIN`, `LEFT JOIN`, `INNER JOIN`, `STRAIGHT_JOIN`, ...).
    JoinClause,
    /// Expression / boolean / comparison operator (`AND`, `OR`, `NOT`, `IN`, `EXISTS`, `BETWEEN`, `LIKE`, `ILIKE`, `IS NULL`, ...).
    Operator,
    /// Ordering / modifier keyword (`ASC`, `DESC`, `NULLS FIRST`, `NULLS LAST`, `DISTINCT`, ...).
    Modifier,
    /// DDL / DML secondary keyword (`INTO`, `VALUES`, `SET`, `ON CONFLICT`, `ON DUPLICATE KEY UPDATE`, ...).
    DmlDdl,
    /// Multi-token snippet (`CASE WHEN ... THEN ... ELSE ... END`).
    Snippet,
}

/// Static definition of a SQL keyword or clause.
#[derive(Debug, Clone, Copy)]
pub struct DialectKeyword {
    /// Canonical uppercase form (e.g. `"SELECT"`, `"LEFT JOIN"`).
    pub text: &'static str,
    /// Optional insert text when different from `text` (e.g. snippets).
    pub insert_text: Option<&'static str>,
    pub role: KeywordRole,
    pub detail: &'static str,
}

/// Static definition of a built-in SQL function.
#[derive(Debug, Clone, Copy)]
pub struct DialectFunction {
    /// Function name without parentheses (e.g. `"COUNT"`, `"STRING_AGG"`).
    pub name: &'static str,
    /// Signature shown in the completion detail (e.g. `"COUNT(expr)"`).
    pub signature: &'static str,
    /// Short description.
    pub detail: &'static str,
    /// Whether this is an aggregate/window function.
    pub is_aggregate_or_window: bool,
}

/// Static definition of a PostgreSQL `::` cast type.
#[derive(Debug, Clone, Copy)]
pub struct DialectCastType {
    pub name: &'static str,
    pub detail: &'static str,
}

/// Dialect dictionary bundle for a given [`EngineKind`].
#[derive(Debug, Clone)]
pub struct DialectDictionary {
    pub engine: EngineKind,
    pub keywords: Vec<DialectKeyword>,
    pub functions: Vec<DialectFunction>,
    pub cast_types: Vec<DialectCastType>,
}

const fn kw(text: &'static str, role: KeywordRole, detail: &'static str) -> DialectKeyword {
    DialectKeyword {
        text,
        insert_text: None,
        role,
        detail,
    }
}

const fn snippet(
    text: &'static str,
    insert_text: &'static str,
    detail: &'static str,
) -> DialectKeyword {
    DialectKeyword {
        text,
        insert_text: Some(insert_text),
        role: KeywordRole::Snippet,
        detail,
    }
}

const fn func(
    name: &'static str,
    signature: &'static str,
    detail: &'static str,
    is_aggregate_or_window: bool,
) -> DialectFunction {
    DialectFunction {
        name,
        signature,
        detail,
        is_aggregate_or_window,
    }
}

const SHARED_KEYWORDS: &[DialectKeyword] = &[
    // Statement start
    kw("SELECT", KeywordRole::StatementStart, "SQL query"),
    kw("WITH", KeywordRole::StatementStart, "Common table expression"),
    kw("INSERT INTO", KeywordRole::StatementStart, "Insert rows"),
    kw("INSERT", KeywordRole::StatementStart, "Insert rows"),
    kw("UPDATE", KeywordRole::StatementStart, "Update rows"),
    kw("DELETE FROM", KeywordRole::StatementStart, "Delete rows"),
    kw("DELETE", KeywordRole::StatementStart, "Delete rows"),
    kw("CREATE TABLE", KeywordRole::StatementStart, "Create table"),
    kw("CREATE INDEX", KeywordRole::StatementStart, "Create index"),
    kw("CREATE VIEW", KeywordRole::StatementStart, "Create view"),
    kw("ALTER TABLE", KeywordRole::StatementStart, "Alter table"),
    kw("DROP TABLE", KeywordRole::StatementStart, "Drop table"),
    kw("TRUNCATE TABLE", KeywordRole::StatementStart, "Truncate table"),
    kw("EXPLAIN", KeywordRole::StatementStart, "Explain query plan"),
    // After SELECT expr
    kw("FROM", KeywordRole::AfterSelectExpr, "Table source clause"),
    kw("AS", KeywordRole::AfterSelectExpr, "Alias"),
    kw("DISTINCT", KeywordRole::Modifier, "Unique rows"),
    // Core clauses
    kw("WHERE", KeywordRole::Clause, "Filter condition"),
    kw("GROUP BY", KeywordRole::Clause, "Group rows"),
    kw("HAVING", KeywordRole::Clause, "Filter groups"),
    kw("ORDER BY", KeywordRole::Clause, "Sort rows"),
    kw("LIMIT", KeywordRole::Clause, "Limit row count"),
    kw("OFFSET", KeywordRole::Clause, "Skip rows"),
    kw("UNION", KeywordRole::Clause, "Combine distinct results"),
    kw("UNION ALL", KeywordRole::Clause, "Combine all results"),
    kw("INTERSECT", KeywordRole::Clause, "Intersect results"),
    kw("EXCEPT", KeywordRole::Clause, "Subtract results"),
    // Joins
    kw("JOIN", KeywordRole::JoinClause, "Inner join"),
    kw("INNER JOIN", KeywordRole::JoinClause, "Inner join"),
    kw("LEFT JOIN", KeywordRole::JoinClause, "Left outer join"),
    kw("RIGHT JOIN", KeywordRole::JoinClause, "Right outer join"),
    kw("FULL OUTER JOIN", KeywordRole::JoinClause, "Full outer join"),
    kw("CROSS JOIN", KeywordRole::JoinClause, "Cartesian join"),
    kw("ON", KeywordRole::JoinClause, "Join predicate"),
    kw("USING", KeywordRole::JoinClause, "Join using columns"),
    // Operators
    kw("AND", KeywordRole::Operator, "Logical AND"),
    kw("OR", KeywordRole::Operator, "Logical OR"),
    kw("NOT", KeywordRole::Operator, "Logical NOT"),
    kw("IN", KeywordRole::Operator, "Set membership"),
    kw("NOT IN", KeywordRole::Operator, "Negated set membership"),
    kw("EXISTS", KeywordRole::Operator, "Subquery existence"),
    kw("NOT EXISTS", KeywordRole::Operator, "Negated existence"),
    kw("BETWEEN", KeywordRole::Operator, "Range predicate"),
    kw("LIKE", KeywordRole::Operator, "Pattern match"),
    kw("NOT LIKE", KeywordRole::Operator, "Negated pattern match"),
    kw("IS NULL", KeywordRole::Operator, "Null check"),
    kw("IS NOT NULL", KeywordRole::Operator, "Non-null check"),
    kw("TRUE", KeywordRole::Operator, "Boolean literal"),
    kw("FALSE", KeywordRole::Operator, "Boolean literal"),
    kw("NULL", KeywordRole::Operator, "Null literal"),
    // Modifiers
    kw("ASC", KeywordRole::Modifier, "Ascending order"),
    kw("DESC", KeywordRole::Modifier, "Descending order"),
    kw("OVER", KeywordRole::Modifier, "Window specification"),
    kw("PARTITION BY", KeywordRole::Modifier, "Window partition"),
    // DML / DDL secondary
    kw("INTO", KeywordRole::DmlDdl, "Target table"),
    kw("VALUES", KeywordRole::DmlDdl, "Row values"),
    kw("SET", KeywordRole::DmlDdl, "Assign column values"),
    kw("DEFAULT", KeywordRole::DmlDdl, "Default value"),
    kw("PRIMARY KEY", KeywordRole::DmlDdl, "Primary key constraint"),
    kw("FOREIGN KEY", KeywordRole::DmlDdl, "Foreign key constraint"),
    kw("REFERENCES", KeywordRole::DmlDdl, "Foreign key target"),
    kw("NOT NULL", KeywordRole::DmlDdl, "Non-null constraint"),
    kw("UNIQUE", KeywordRole::DmlDdl, "Unique constraint"),
    // Snippets
    snippet(
        "CASE WHEN ... THEN ... ELSE ... END",
        "CASE WHEN  THEN  ELSE  END",
        "Conditional expression",
    ),
];

const MYSQL_EXTRA_KEYWORDS: &[DialectKeyword] = &[
    kw("STRAIGHT_JOIN", KeywordRole::JoinClause, "MySQL forced-order join"),
    kw(
        "ON DUPLICATE KEY UPDATE",
        KeywordRole::DmlDdl,
        "MySQL upsert clause",
    ),
    kw("FORCE INDEX", KeywordRole::Clause, "MySQL index hint"),
    kw("USE INDEX", KeywordRole::Clause, "MySQL index hint"),
    kw("IGNORE INDEX", KeywordRole::Clause, "MySQL index hint"),
    kw("IGNORE", KeywordRole::DmlDdl, "MySQL ignore errors"),
    kw("SHOW TABLES", KeywordRole::StatementStart, "List tables"),
    kw("SHOW DATABASES", KeywordRole::StatementStart, "List databases"),
    kw(
        "SHOW CREATE TABLE",
        KeywordRole::StatementStart,
        "Show table DDL",
    ),
    kw(
        "SHOW PROCESSLIST",
        KeywordRole::StatementStart,
        "Show active queries",
    ),
    kw(
        "EXPLAIN FORMAT=JSON",
        KeywordRole::StatementStart,
        "Explain plan as JSON",
    ),
    kw("DESCRIBE", KeywordRole::StatementStart, "Describe table"),
    kw("USE", KeywordRole::StatementStart, "Switch active database"),
    kw("AUTO_INCREMENT", KeywordRole::DmlDdl, "MySQL auto-increment"),
    kw("ENGINE=InnoDB", KeywordRole::DmlDdl, "InnoDB storage engine"),
    kw("REGEXP", KeywordRole::Operator, "MySQL regex match"),
];

const MARIADB_EXTRA_KEYWORDS: &[DialectKeyword] = &[
    kw("RETURNING", KeywordRole::Clause, "MariaDB returning clause"),
    kw("SEQUENCE", KeywordRole::DmlDdl, "MariaDB sequence"),
];

const POSTGRES_EXTRA_KEYWORDS: &[DialectKeyword] = &[
    kw("ILIKE", KeywordRole::Operator, "Case-insensitive LIKE"),
    kw("NOT ILIKE", KeywordRole::Operator, "Negated ILIKE"),
    kw("SIMILAR TO", KeywordRole::Operator, "SQL regex match"),
    kw("RETURNING", KeywordRole::Clause, "Return modified rows"),
    kw(
        "ON CONFLICT DO NOTHING",
        KeywordRole::DmlDdl,
        "PostgreSQL ignore conflict",
    ),
    kw(
        "ON CONFLICT (...) DO UPDATE SET",
        KeywordRole::DmlDdl,
        "PostgreSQL upsert clause",
    ),
    kw("ON CONFLICT", KeywordRole::DmlDdl, "PostgreSQL conflict clause"),
    kw("DISTINCT ON", KeywordRole::Modifier, "First row per group"),
    kw("LATERAL", KeywordRole::JoinClause, "Lateral subquery"),
    kw("FILTER (WHERE ...)", KeywordRole::Modifier, "Aggregate filter"),
    kw(
        "EXPLAIN (ANALYZE, BUFFERS)",
        KeywordRole::StatementStart,
        "Explain with runtime stats",
    ),
    kw("FETCH FIRST", KeywordRole::Clause, "Standard row limit"),
    kw("NULLS FIRST", KeywordRole::Modifier, "Sort nulls first"),
    kw("NULLS LAST", KeywordRole::Modifier, "Sort nulls last"),
    kw("RECURSIVE", KeywordRole::Modifier, "Recursive CTE"),
    kw("MATERIALIZED", KeywordRole::Modifier, "Materialized CTE/view"),
    kw("CONCURRENTLY", KeywordRole::DmlDdl, "Non-blocking index/refresh"),
];

const SHARED_FUNCTIONS: &[DialectFunction] = &[
    // Aggregates
    func("COUNT", "COUNT(expr)", "Aggregate row count", true),
    func("SUM", "SUM(expr)", "Aggregate sum", true),
    func("AVG", "AVG(expr)", "Aggregate average", true),
    func("MIN", "MIN(expr)", "Aggregate minimum", true),
    func("MAX", "MAX(expr)", "Aggregate maximum", true),
    // Window functions
    func("ROW_NUMBER", "ROW_NUMBER() OVER (...)", "Window row number", true),
    func("RANK", "RANK() OVER (...)", "Window rank with gaps", true),
    func("DENSE_RANK", "DENSE_RANK() OVER (...)", "Window rank without gaps", true),
    func("LAG", "LAG(expr, offset, default)", "Previous row value", true),
    func("LEAD", "LEAD(expr, offset, default)", "Next row value", true),
    func("FIRST_VALUE", "FIRST_VALUE(expr)", "First value in window", true),
    func("LAST_VALUE", "LAST_VALUE(expr)", "Last value in window", true),
    func("NTH_VALUE", "NTH_VALUE(expr, n)", "Nth value in window", true),
    func("NTILE", "NTILE(n)", "Bucketize window rows", true),
    // Scalar standard functions
    func("COALESCE", "COALESCE(a, b, ...)", "First non-null value", false),
    func("NULLIF", "NULLIF(a, b)", "Return NULL if a = b", false),
    func("CAST", "CAST(expr AS type)", "Convert expression type", false),
    func("LOWER", "LOWER(str)", "Convert to lowercase", false),
    func("UPPER", "UPPER(str)", "Convert to uppercase", false),
    func("TRIM", "TRIM(str)", "Trim leading/trailing whitespace", false),
    func("LTRIM", "LTRIM(str)", "Trim leading whitespace", false),
    func("RTRIM", "RTRIM(str)", "Trim trailing whitespace", false),
    func("LENGTH", "LENGTH(str)", "String length", false),
    func("CHAR_LENGTH", "CHAR_LENGTH(str)", "Character count", false),
    func("SUBSTRING", "SUBSTRING(str, start, len)", "Extract substring", false),
    func("REPLACE", "REPLACE(str, from, to)", "Replace occurrences", false),
    func("CONCAT", "CONCAT(a, b, ...)", "Concatenate strings", false),
    func("ABS", "ABS(x)", "Absolute value", false),
    func("ROUND", "ROUND(x, digits)", "Round numeric value", false),
    func("FLOOR", "FLOOR(x)", "Round down to integer", false),
    func("CEIL", "CEIL(x)", "Round up to integer", false),
    func("MOD", "MOD(a, b)", "Modulo remainder", false),
    func("POWER", "POWER(base, exp)", "Exponentiation", false),
    func("SQRT", "SQRT(x)", "Square root", false),
    func("NOW", "NOW()", "Current timestamp", false),
    func("CURRENT_TIMESTAMP", "CURRENT_TIMESTAMP", "Current timestamp", false),
    func("CURRENT_DATE", "CURRENT_DATE", "Current date", false),
    func("EXTRACT", "EXTRACT(field FROM source)", "Extract date/time field", false),
];

const MYSQL_FUNCTIONS: &[DialectFunction] = &[
    func("IFNULL", "IFNULL(expr1, expr2)", "MySQL fallback if null", false),
    func("IF", "IF(cond, true_val, false_val)", "MySQL conditional", false),
    func("GROUP_CONCAT", "GROUP_CONCAT(expr SEPARATOR ',')", "MySQL string aggregation", true),
    func("JSON_EXTRACT", "JSON_EXTRACT(doc, path)", "MySQL extract JSON path", false),
    func("JSON_UNQUOTE", "JSON_UNQUOTE(val)", "MySQL unquote JSON string", false),
    func("JSON_OBJECT", "JSON_OBJECT(k1, v1, ...)", "MySQL construct JSON object", false),
    func("JSON_ARRAY", "JSON_ARRAY(v1, v2, ...)", "MySQL construct JSON array", false),
    func("JSON_CONTAINS", "JSON_CONTAINS(target, candidate)", "MySQL JSON containment", false),
    func("JSON_ARRAYAGG", "JSON_ARRAYAGG(expr)", "MySQL JSON array aggregate", true),
    func("JSON_OBJECTAGG", "JSON_OBJECTAGG(k, v)", "MySQL JSON object aggregate", true),
    func("DATE_FORMAT", "DATE_FORMAT(date, format)", "MySQL format date", false),
    func("STR_TO_DATE", "STR_TO_DATE(str, format)", "MySQL parse date string", false),
    func("CURDATE", "CURDATE()", "MySQL current date", false),
    func("CURTIME", "CURTIME()", "MySQL current time", false),
    func("UNIX_TIMESTAMP", "UNIX_TIMESTAMP(date)", "MySQL epoch seconds", false),
    func("FROM_UNIXTIME", "FROM_UNIXTIME(ts)", "MySQL timestamp from epoch", false),
    func("DATEDIFF", "DATEDIFF(d1, d2)", "MySQL days between dates", false),
    func("TIMESTAMPDIFF", "TIMESTAMPDIFF(unit, d1, d2)", "MySQL diff in unit", false),
    func("DATE_ADD", "DATE_ADD(date, INTERVAL n unit)", "MySQL add interval", false),
    func("DATE_SUB", "DATE_SUB(date, INTERVAL n unit)", "MySQL subtract interval", false),
    func("CONCAT_WS", "CONCAT_WS(sep, a, b, ...)", "MySQL concat with separator", false),
    func("SUBSTRING_INDEX", "SUBSTRING_INDEX(str, delim, count)", "MySQL split substring", false),
    func("FIND_IN_SET", "FIND_IN_SET(needle, csv)", "MySQL find in comma list", false),
    func("REGEXP_LIKE", "REGEXP_LIKE(expr, pat)", "MySQL regex match", false),
    func("REGEXP_REPLACE", "REGEXP_REPLACE(expr, pat, repl)", "MySQL regex replace", false),
    func("UUID", "UUID()", "MySQL generate UUID v1", false),
    func("MD5", "MD5(str)", "MD5 hex digest", false),
    func("SHA2", "SHA2(str, hash_len)", "SHA-2 hex digest", false),
    func("LAST_INSERT_ID", "LAST_INSERT_ID()", "Last auto-increment ID", false),
    func("DATABASE", "DATABASE()", "Current active database", false),
    func("VERSION", "VERSION()", "MySQL server version", false),
];

const POSTGRES_FUNCTIONS: &[DialectFunction] = &[
    func("STRING_AGG", "STRING_AGG(expr, delim)", "PostgreSQL string aggregate", true),
    func("ARRAY_AGG", "ARRAY_AGG(expr)", "PostgreSQL array aggregate", true),
    func("BOOL_AND", "BOOL_AND(expr)", "PostgreSQL boolean AND aggregate", true),
    func("BOOL_OR", "BOOL_OR(expr)", "PostgreSQL boolean OR aggregate", true),
    func("JSONB_AGG", "JSONB_AGG(expr)", "PostgreSQL JSONB array aggregate", true),
    func("JSONB_OBJECT_AGG", "JSONB_OBJECT_AGG(k, v)", "PostgreSQL JSONB object aggregate", true),
    func("JSONB_BUILD_OBJECT", "JSONB_BUILD_OBJECT(k, v, ...)", "Construct JSONB object", false),
    func("JSONB_BUILD_ARRAY", "JSONB_BUILD_ARRAY(v1, ...)", "Construct JSONB array", false),
    func("JSONB_EXTRACT_PATH_TEXT", "JSONB_EXTRACT_PATH_TEXT(doc, ...)", "Extract JSONB path as text", false),
    func("JSONB_ARRAY_ELEMENTS", "JSONB_ARRAY_ELEMENTS(arr)", "Expand JSONB array to rows", false),
    func("JSONB_ARRAY_ELEMENTS_TEXT", "JSONB_ARRAY_ELEMENTS_TEXT(arr)", "Expand JSONB array to text rows", false),
    func("JSONB_EACH", "JSONB_EACH(obj)", "Expand JSONB object to key/value rows", false),
    func("TO_CHAR", "TO_CHAR(val, fmt)", "PostgreSQL format date/number", false),
    func("TO_TIMESTAMP", "TO_TIMESTAMP(str, fmt)", "PostgreSQL parse timestamp", false),
    func("TO_DATE", "TO_DATE(str, fmt)", "PostgreSQL parse date", false),
    func("DATE_TRUNC", "DATE_TRUNC(field, source)", "Truncate timestamp to precision", false),
    func("DATE_PART", "DATE_PART(field, source)", "Extract date/time subfield", false),
    func("AGE", "AGE(ts1, ts2)", "Interval between timestamps", false),
    func("REGEXP_REPLACE", "REGEXP_REPLACE(str, pat, repl)", "PostgreSQL regex replace", false),
    func("REGEXP_MATCHES", "REGEXP_MATCHES(str, pat)", "PostgreSQL regex matches", false),
    func("UNNEST", "UNNEST(array)", "Expand array to set of rows", false),
    func("GENERATE_SERIES", "GENERATE_SERIES(start, stop, step)", "Generate series of rows", false),
    func("FORMAT", "FORMAT(fmt, args...)", "PostgreSQL sprintf-style format", false),
    func("PG_SIZE_PRETTY", "PG_SIZE_PRETTY(bytes)", "Human-readable byte size", false),
    func("PG_TOTAL_RELATION_SIZE", "PG_TOTAL_RELATION_SIZE(rel)", "Total disk size of table", false),
    func("GEN_RANDOM_UUID", "GEN_RANDOM_UUID()", "Generate UUID v4", false),
    func("CONVERT_FROM", "CONVERT_FROM(data, encoding)", "Convert bytea to text", false),
    func("FORMAT_TYPE", "FORMAT_TYPE(type_oid, typemod)", "Format PostgreSQL type name", false),
    func("SPLIT_PART", "SPLIT_PART(str, delim, field)", "Split string and pick field", false),
    func("ARRAY_LENGTH", "ARRAY_LENGTH(arr, dim)", "Length of array dimension", false),
    func("CURRENT_SCHEMA", "CURRENT_SCHEMA()", "Current active schema", false),
];

const POSTGRES_CAST_TYPES: &[DialectCastType] = &[
    DialectCastType { name: "text", detail: "PostgreSQL text" },
    DialectCastType { name: "varchar", detail: "Variable-length string" },
    DialectCastType { name: "int", detail: "32-bit integer" },
    DialectCastType { name: "integer", detail: "32-bit integer" },
    DialectCastType { name: "bigint", detail: "64-bit integer" },
    DialectCastType { name: "smallint", detail: "16-bit integer" },
    DialectCastType { name: "numeric", detail: "Arbitrary precision decimal" },
    DialectCastType { name: "double precision", detail: "64-bit float" },
    DialectCastType { name: "real", detail: "32-bit float" },
    DialectCastType { name: "boolean", detail: "Boolean true/false" },
    DialectCastType { name: "jsonb", detail: "Binary JSON" },
    DialectCastType { name: "json", detail: "Text JSON" },
    DialectCastType { name: "uuid", detail: "UUID" },
    DialectCastType { name: "date", detail: "Calendar date" },
    DialectCastType { name: "time", detail: "Time of day" },
    DialectCastType { name: "timestamp", detail: "Timestamp without time zone" },
    DialectCastType { name: "timestamptz", detail: "Timestamp with time zone" },
    DialectCastType { name: "interval", detail: "Time span" },
    DialectCastType { name: "bytea", detail: "Binary byte array" },
    DialectCastType { name: "inet", detail: "IPv4/IPv6 host address" },
    DialectCastType { name: "regclass", detail: "Relation OID" },
    DialectCastType { name: "text[]", detail: "Text array" },
    DialectCastType { name: "int[]", detail: "Integer array" },
];

/// Builds the [`DialectDictionary`] for the given [`EngineKind`].
pub fn dictionary_for_engine(engine: EngineKind) -> DialectDictionary {
    let mut keywords = SHARED_KEYWORDS.to_vec();
    let mut functions = SHARED_FUNCTIONS.to_vec();
    let mut cast_types = Vec::new();

    match engine {
        EngineKind::MySql => {
            keywords.extend_from_slice(MYSQL_EXTRA_KEYWORDS);
            functions.extend_from_slice(MYSQL_FUNCTIONS);
        }
        EngineKind::MariaDb => {
            keywords.extend_from_slice(MYSQL_EXTRA_KEYWORDS);
            keywords.extend_from_slice(MARIADB_EXTRA_KEYWORDS);
            functions.extend_from_slice(MYSQL_FUNCTIONS);
        }
        EngineKind::PostgreSql => {
            keywords.extend_from_slice(POSTGRES_EXTRA_KEYWORDS);
            functions.extend_from_slice(POSTGRES_FUNCTIONS);
            cast_types.extend_from_slice(POSTGRES_CAST_TYPES);
        }
    }

    DialectDictionary {
        engine,
        keywords,
        functions,
        cast_types,
    }
}

/// Quotes an identifier only if it contains special characters or spaces, using the engine's quote style.
pub fn quote_identifier_if_needed(engine: EngineKind, ident: &str) -> String {
    let needs_quotes = ident.is_empty()
        || ident.as_bytes()[0].is_ascii_digit()
        || !ident
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if !needs_quotes {
        return ident.to_string();
    }
    match engine {
        EngineKind::MySql | EngineKind::MariaDb => {
            format!("`{}`", ident.replace('`', "``"))
        }
        EngineKind::PostgreSql => {
            format!("\"{}\"", ident.replace('"', "\"\""))
        }
    }
}
