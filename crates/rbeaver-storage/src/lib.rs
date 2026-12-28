//! Local SQLite persistence (connections, query history, saved scripts)
//! and OS Keyring secret management for RBeaver.

pub mod db;
pub mod error;
pub mod models;
pub mod secrets;

pub const APP_QUALIFIER: &str = "dev";
pub const APP_ORGANIZATION: &str = "rbeaver";
pub const APP_NAME: &str = "RBeaver";

pub use db::{LocalStore, default_db_path};
pub use error::{StorageError, StorageResult};
pub use models::{QueryHistoryEntry, SavedScript};
pub use secrets::{InMemorySecretStore, KeyringSecretStore, SecretStore};
