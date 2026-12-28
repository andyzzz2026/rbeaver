//! Pure-Rust PostgreSQL driver built on `tokio-postgres` + `tokio-postgres-rustls`.

pub mod ddl;
pub mod session;
pub mod tls;
pub mod types;

pub const DRIVER_ID: &str = "postgres";
pub const DEFAULT_PORT: u16 = 5432;

pub use ddl::{generate_postgres_ddl, generate_postgres_dml, reconstruct_create_table_ddl};
pub use session::{PostgresDriver, PostgresSession};
pub use types::{decode_pg_cell, decode_pg_numeric_binary, map_pg_type};
