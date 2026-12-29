//! Pure-Rust PostgreSQL driver built on `tokio-postgres` + `tokio-postgres-rustls`.

pub mod ddl;
pub mod session;
pub mod tls;
pub mod types;

pub const DRIVER_ID: &str = "postgres";
pub const DEFAULT_PORT: u16 = 5432;

pub use ddl::{generate_postgres_ddl, generate_postgres_dml, reconstruct_create_table_ddl};
pub use session::{PostgresDriver, PostgresSession};
pub use types::{
    decode_pg_cell, decode_pg_geometric_binary, decode_pg_inet_binary, decode_pg_interval_binary,
    decode_pg_macaddr_binary, decode_pg_money_binary, decode_pg_numeric_binary,
    decode_pg_timetz_binary, format_pg_fallback_payload, format_pg_text_array, map_pg_type,
};
