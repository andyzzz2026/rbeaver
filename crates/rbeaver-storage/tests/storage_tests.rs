use chrono::Duration;
use rbeaver_core::{ConnectionConfig, ConnectionSecrets, EngineKind, EnvironmentTag, SshTunnelConfig};
use rbeaver_storage::{
    InMemorySecretStore, KeyringSecretStore, LocalStore, QueryHistoryEntry, SavedScript,
    SecretStore,
};
use uuid::Uuid;

#[test]
fn sqlite_connections_crud_roundtrip() {
    let store = LocalStore::open_in_memory().expect("open in-memory SQLite");

    let mut pg = ConnectionConfig::new("Zeta Postgres", EngineKind::PostgreSql, "10.0.0.5", "pguser");
    pg.default_database = Some("appdb".into());
    pg.env_tag = EnvironmentTag::Staging;
    pg.ssh_tunnel = Some(SshTunnelConfig::with_password("bastion.example.com", "jump"));

    let mut mysql = ConnectionConfig::new("Alpha MySQL", EngineKind::MySql, "127.0.0.1", "root");
    mysql.read_only = true;

    store.save_connection(&pg).unwrap();
    store.save_connection(&mysql).unwrap();

    // Listed alphabetically (case-insensitive)
    let all = store.list_connections().unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].name, "Alpha MySQL");
    assert_eq!(all[1].name, "Zeta Postgres");

    // Update existing connection
    pg.name = "Beta Postgres".into();
    pg.read_only = true;
    store.save_connection(&pg).unwrap();

    let fetched = store.get_connection(pg.id).unwrap().expect("connection exists");
    assert_eq!(fetched.name, "Beta Postgres");
    assert!(fetched.read_only);
    assert_eq!(fetched.ssh_tunnel, pg.ssh_tunnel);

    // Delete
    assert!(store.delete_connection(mysql.id).unwrap());
    assert!(!store.delete_connection(mysql.id).unwrap());
    assert_eq!(store.list_connections().unwrap().len(), 1);
}

#[test]
fn sqlite_query_history_crud_and_search() {
    let store = LocalStore::open_in_memory().unwrap();
    let conn_a = Uuid::new_v4();
    let conn_b = Uuid::new_v4();

    let e1 = QueryHistoryEntry::success(Some(conn_a), Some("shop".into()), "SELECT * FROM orders", 12, Some(200));
    let mut e2 = QueryHistoryEntry::failure(Some(conn_a), Some("shop".into()), "SELECT * FROM missing_tbl", 4, "table does not exist");
    let mut e3 = QueryHistoryEntry::success(Some(conn_b), Some("analytics".into()), "SELECT count(*) FROM events", 45, Some(1));

    // Ensure deterministic ordering by executed_at
    e2.executed_at = e1.executed_at + Duration::seconds(1);
    e3.executed_at = e1.executed_at + Duration::seconds(2);

    store.add_query_history(&e1).unwrap();
    store.add_query_history(&e2).unwrap();
    store.add_query_history(&e3).unwrap();

    let all = store.list_query_history(None, 10).unwrap();
    assert_eq!(all.len(), 3);
    assert_eq!(all[0].id, e3.id);
    assert_eq!(all[1].id, e2.id);
    assert!(!all[1].success);
    assert_eq!(all[1].error_message.as_deref(), Some("table does not exist"));

    let only_a = store.list_query_history(Some(conn_a), 10).unwrap();
    assert_eq!(only_a.len(), 2);

    let matches = store.search_query_history("orders", 10).unwrap();
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].id, e1.id);

    let cleared = store.clear_query_history(Some(conn_a)).unwrap();
    assert_eq!(cleared, 2);
    assert_eq!(store.list_query_history(None, 10).unwrap().len(), 1);
}

#[test]
fn sqlite_saved_scripts_crud() {
    let store = LocalStore::open_in_memory().unwrap();
    let conn_id = Uuid::new_v4();

    let mut script = SavedScript::new("Daily report", Some(conn_id), Some("sales".into()), "SELECT 1;");
    store.save_script(&script).unwrap();

    script.sql = "SELECT 2;".into();
    store.save_script(&script).unwrap();

    let loaded = store.get_script(script.id).unwrap().expect("script exists");
    assert_eq!(loaded.sql, "SELECT 2;");

    assert_eq!(store.list_scripts(Some(conn_id)).unwrap().len(), 1);
    assert!(store.delete_script(script.id).unwrap());
    assert!(store.get_script(script.id).unwrap().is_none());
}

#[test]
fn sqlite_persists_across_reopen_on_disk() {
    let tmp_dir = std::env::temp_dir().join(format!("rbeaver_test_{}", Uuid::new_v4()));
    let db_path = tmp_dir.join("rbeaver.db");

    let cfg = ConnectionConfig::new("Disk Test", EngineKind::MariaDb, "localhost", "dev");
    {
        let store = LocalStore::open_path(&db_path).unwrap();
        store.save_connection(&cfg).unwrap();
    }

    // Reopen and verify migrations are idempotent and data persisted
    {
        let store = LocalStore::open_path(&db_path).unwrap();
        let loaded = store.get_connection(cfg.id).unwrap().expect("persisted config");
        assert_eq!(loaded, cfg);
    }

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn in_memory_secret_store_roundtrip() {
    let store = InMemorySecretStore::new();
    let id = Uuid::new_v4();

    assert!(store.get_secrets(id).unwrap().is_empty());

    let secrets = ConnectionSecrets {
        db_password: Some("db_pw_123".into()),
        ssh_password: Some("ssh_pw_456".into()),
        ssh_key_passphrase: None,
    };
    store.set_secrets(id, &secrets).unwrap();
    assert_eq!(store.get_secrets(id).unwrap(), secrets);

    store.delete_secrets(id).unwrap();
    assert!(store.get_secrets(id).unwrap().is_empty());
}

#[test]
fn os_keyring_secret_store_roundtrip() {
    // Uses a dedicated test service name and unique UUID, and always cleans up after itself.
    let store = KeyringSecretStore::new("dev.rbeaver.RBeaver.UnitTest");
    let id = Uuid::new_v4();

    let secrets = ConnectionSecrets {
        db_password: Some("win_cred_db_secret!".into()),
        ssh_password: None,
        ssh_key_passphrase: Some("win_cred_key_pass!".into()),
    };

    store.set_secrets(id, &secrets).expect("write secrets to OS keyring");
    let fetched = store.get_secrets(id).expect("read secrets from OS keyring");
    assert_eq!(fetched, secrets);

    // Clear one field and update
    let updated = ConnectionSecrets {
        db_password: Some("rotated_secret".into()),
        ssh_password: None,
        ssh_key_passphrase: None,
    };
    store.set_secrets(id, &updated).expect("update secrets in OS keyring");
    assert_eq!(store.get_secrets(id).unwrap(), updated);

    // Cleanup
    store.delete_secrets(id).expect("delete secrets from OS keyring");
    assert!(store.get_secrets(id).unwrap().is_empty());
}

#[test]
fn sqlite_app_settings_crud_and_v1_migration() {
    let tmp_dir = std::env::temp_dir().join(format!("rbeaver_settings_test_{}", Uuid::new_v4()));
    let db_path = tmp_dir.join("rbeaver.db");
    std::fs::create_dir_all(&tmp_dir).unwrap();

    // Simulate a legacy schema v1 database with an existing connection profile.
    let cfg = ConnectionConfig::new("Legacy Conn", EngineKind::PostgreSql, "127.0.0.1", "pg");
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY, applied_at TEXT NOT NULL);
             CREATE TABLE connections (
                 id TEXT PRIMARY KEY, name TEXT NOT NULL, engine TEXT NOT NULL,
                 config_json TEXT NOT NULL, created_at TEXT NOT NULL, updated_at TEXT NOT NULL
             );
             CREATE TABLE query_history (
                 id TEXT PRIMARY KEY, connection_id TEXT, database_name TEXT, sql TEXT NOT NULL,
                 executed_at TEXT NOT NULL, execution_time_ms INTEGER NOT NULL, row_count INTEGER,
                 success INTEGER NOT NULL, error_message TEXT
             );
             CREATE TABLE saved_scripts (
                 id TEXT PRIMARY KEY, name TEXT NOT NULL, connection_id TEXT, database_name TEXT,
                 sql TEXT NOT NULL, created_at TEXT NOT NULL, updated_at TEXT NOT NULL
             );
             INSERT INTO schema_migrations (version, applied_at) VALUES (1, '2026-01-01T00:00:00Z');",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO connections (id, name, engine, config_json, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![
                cfg.id.to_string(),
                cfg.name,
                cfg.engine.as_str(),
                serde_json::to_string(&cfg).unwrap(),
                cfg.created_at.to_rfc3339(),
                cfg.updated_at.to_rfc3339(),
            ],
        )
        .unwrap();
    }

    // Reopen through LocalStore: must migrate v1 -> v2 without losing existing data.
    {
        let store = LocalStore::open_path(&db_path).unwrap();
        assert_eq!(store.list_connections().unwrap(), vec![cfg.clone()]);
        assert_eq!(store.get_setting("theme_mode").unwrap(), None);

        store.set_setting("theme_mode", "dark").unwrap();
        assert_eq!(store.get_setting("theme_mode").unwrap().as_deref(), Some("dark"));

        store.set_setting("theme_mode", "light").unwrap();
        assert_eq!(store.get_setting("theme_mode").unwrap().as_deref(), Some("light"));
    }

    // Reopen again to verify persistence across sessions and idempotent migration.
    {
        let store = LocalStore::open_path(&db_path).unwrap();
        assert_eq!(store.get_setting("theme_mode").unwrap().as_deref(), Some("light"));
        assert_eq!(store.list_connections().unwrap().len(), 1);
    }

    let _ = std::fs::remove_dir_all(&tmp_dir);
}
