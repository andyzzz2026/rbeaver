//! Pure-Rust MySQL and MariaDB driver built on `mysql_async` + `rustls`.

pub mod ddl;
pub mod session;
pub mod types;

pub const DRIVER_ID: &str = "mysql";
pub const DEFAULT_PORT: u16 = 3306;

pub use ddl::{generate_mysql_ddl, generate_mysql_dml};
pub use session::{MySqlDriver, MySqlSession};
pub use types::{column_to_meta, map_mysql_column_type, mysql_value_to_cell};
