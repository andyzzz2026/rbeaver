use rbeaver_core::ConnectionSecrets;
use std::collections::HashMap;
use std::sync::RwLock;
use uuid::Uuid;

use crate::error::{StorageError, StorageResult};

const DEFAULT_KEYRING_SERVICE: &str = "dev.rbeaver.RBeaver";

/// Abstraction over OS-native secret storage (Windows Credential Manager, macOS Keychain,
/// Linux Secret Service) with an in-memory implementation for unit tests.
pub trait SecretStore: Send + Sync {
    fn set_secrets(&self, connection_id: Uuid, secrets: &ConnectionSecrets) -> StorageResult<()>;
    fn get_secrets(&self, connection_id: Uuid) -> StorageResult<ConnectionSecrets>;
    fn delete_secrets(&self, connection_id: Uuid) -> StorageResult<()>;
}

/// OS Keyring backed secret store using the `keyring` crate.
#[derive(Debug, Clone)]
pub struct KeyringSecretStore {
    service: String,
}

impl Default for KeyringSecretStore {
    fn default() -> Self {
        Self::new(DEFAULT_KEYRING_SERVICE)
    }
}

impl KeyringSecretStore {
    pub fn new(service: impl Into<String>) -> Self {
        Self {
            service: service.into(),
        }
    }

    fn key_name(connection_id: Uuid, field: &str) -> String {
        format!("conn:{connection_id}:{field}")
    }

    fn entry(&self, connection_id: Uuid, field: &str) -> StorageResult<keyring::Entry> {
        let key = Self::key_name(connection_id, field);
        keyring::Entry::new(&self.service, &key).map_err(|e| StorageError::Keyring(e.to_string()))
    }

    fn set_or_delete_field(
        &self,
        connection_id: Uuid,
        field: &str,
        value: Option<&str>,
    ) -> StorageResult<()> {
        let entry = self.entry(connection_id, field)?;
        match value.filter(|v| !v.is_empty()) {
            Some(secret) => entry
                .set_password(secret)
                .map_err(|e| StorageError::Keyring(e.to_string())),
            None => match entry.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                Err(e) => Err(StorageError::Keyring(e.to_string())),
            },
        }
    }

    fn get_field(&self, connection_id: Uuid, field: &str) -> StorageResult<Option<String>> {
        let entry = self.entry(connection_id, field)?;
        match entry.get_password() {
            Ok(secret) => Ok(Some(secret)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(StorageError::Keyring(e.to_string())),
        }
    }
}

impl SecretStore for KeyringSecretStore {
    fn set_secrets(&self, connection_id: Uuid, secrets: &ConnectionSecrets) -> StorageResult<()> {
        self.set_or_delete_field(connection_id, "db_password", secrets.db_password.as_deref())?;
        self.set_or_delete_field(
            connection_id,
            "ssh_password",
            secrets.ssh_password.as_deref(),
        )?;
        self.set_or_delete_field(
            connection_id,
            "ssh_key_passphrase",
            secrets.ssh_key_passphrase.as_deref(),
        )?;
        Ok(())
    }

    fn get_secrets(&self, connection_id: Uuid) -> StorageResult<ConnectionSecrets> {
        Ok(ConnectionSecrets {
            db_password: self.get_field(connection_id, "db_password")?,
            ssh_password: self.get_field(connection_id, "ssh_password")?,
            ssh_key_passphrase: self.get_field(connection_id, "ssh_key_passphrase")?,
        })
    }

    fn delete_secrets(&self, connection_id: Uuid) -> StorageResult<()> {
        self.set_or_delete_field(connection_id, "db_password", None)?;
        self.set_or_delete_field(connection_id, "ssh_password", None)?;
        self.set_or_delete_field(connection_id, "ssh_key_passphrase", None)?;
        Ok(())
    }
}

/// Thread-safe in-memory `SecretStore` implementation for unit tests and headless environments.
#[derive(Debug, Default)]
pub struct InMemorySecretStore {
    entries: RwLock<HashMap<Uuid, ConnectionSecrets>>,
}

impl InMemorySecretStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl SecretStore for InMemorySecretStore {
    fn set_secrets(&self, connection_id: Uuid, secrets: &ConnectionSecrets) -> StorageResult<()> {
        let mut guard = self
            .entries
            .write()
            .map_err(|_| StorageError::Keyring("in-memory secret store lock poisoned".into()))?;
        if secrets.is_empty() {
            guard.remove(&connection_id);
        } else {
            guard.insert(connection_id, secrets.clone());
        }
        Ok(())
    }

    fn get_secrets(&self, connection_id: Uuid) -> StorageResult<ConnectionSecrets> {
        let guard = self
            .entries
            .read()
            .map_err(|_| StorageError::Keyring("in-memory secret store lock poisoned".into()))?;
        Ok(guard.get(&connection_id).cloned().unwrap_or_default())
    }

    fn delete_secrets(&self, connection_id: Uuid) -> StorageResult<()> {
        let mut guard = self
            .entries
            .write()
            .map_err(|_| StorageError::Keyring("in-memory secret store lock poisoned".into()))?;
        guard.remove(&connection_id);
        Ok(())
    }
}
