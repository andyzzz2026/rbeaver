use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fmt;
use uuid::Uuid;

/// Supported database engines (extensible in later phases for external drivers).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineKind {
    MySql,
    MariaDb,
    PostgreSql,
}

impl EngineKind {
    pub const fn default_port(self) -> u16 {
        match self {
            Self::MySql | Self::MariaDb => 3306,
            Self::PostgreSql => 5432,
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::MySql => "MySQL",
            Self::MariaDb => "MariaDB",
            Self::PostgreSql => "PostgreSQL",
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MySql => "mysql",
            Self::MariaDb => "mariadb",
            Self::PostgreSql => "postgresql",
        }
    }

    /// Quotes an SQL identifier using the dialect's native quoting rules.
    pub fn quote_ident(self, ident: &str) -> String {
        match self {
            Self::MySql | Self::MariaDb => {
                let escaped = ident.replace('`', "``");
                format!("`{escaped}`")
            }
            Self::PostgreSql => {
                let escaped = ident.replace('"', "\"\"");
                format!("\"{escaped}\"")
            }
        }
    }

    /// Quotes a possibly schema-qualified identifier (e.g., `schema.table`).
    pub fn quote_qualified(self, schema: Option<&str>, name: &str) -> String {
        match schema.filter(|s| !s.trim().is_empty()) {
            Some(s) => format!("{}.{}", self.quote_ident(s), self.quote_ident(name)),
            None => self.quote_ident(name),
        }
    }
}

impl fmt::Display for EngineKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.display_name())
    }
}

/// Environment tag used to drive production safety guards and visual accents.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnvironmentTag {
    #[default]
    Local,
    Dev,
    Staging,
    Production,
}

impl EnvironmentTag {
    pub const fn is_production(self) -> bool {
        matches!(self, Self::Production)
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Local => "Local",
            Self::Dev => "Dev",
            Self::Staging => "Staging",
            Self::Production => "Production",
        }
    }
}

impl fmt::Display for EnvironmentTag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.display_name())
    }
}

/// TLS/SSL connection mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TlsMode {
    Disable,
    #[default]
    Prefer,
    Require,
    VerifyCa,
    VerifyFull,
}

/// Authentication method for an SSH jump host.
/// Passwords and key passphrases are NEVER stored here; they live in `ConnectionSecrets`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SshAuthMethod {
    Password,
    PrivateKey {
        path: String,
        #[serde(default)]
        has_passphrase: bool,
    },
}

/// SSH tunnel configuration for reaching databases behind a bastion/jump host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshTunnelConfig {
    pub host: String,
    #[serde(default = "default_ssh_port")]
    pub port: u16,
    pub username: String,
    pub auth: SshAuthMethod,
}

const fn default_ssh_port() -> u16 {
    22
}

impl SshTunnelConfig {
    pub fn with_password(host: impl Into<String>, username: impl Into<String>) -> Self {
        Self {
            host: host.into(),
            port: default_ssh_port(),
            username: username.into(),
            auth: SshAuthMethod::Password,
        }
    }

    pub fn with_private_key(
        host: impl Into<String>,
        username: impl Into<String>,
        key_path: impl Into<String>,
        has_passphrase: bool,
    ) -> Self {
        Self {
            host: host.into(),
            port: default_ssh_port(),
            username: username.into(),
            auth: SshAuthMethod::PrivateKey {
                path: key_path.into(),
                has_passphrase,
            },
        }
    }
}

/// Serializable database connection profile.
///
/// Security invariant: this struct MUST NOT contain plaintext passwords,
/// SSH passwords, or private key passphrases. All secrets are stored
/// exclusively in the OS Keyring via `rbeaver-storage::SecretStore`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionConfig {
    pub id: Uuid,
    pub name: String,
    pub engine: EngineKind,
    pub host: String,
    pub port: u16,
    pub username: String,
    #[serde(default)]
    pub default_database: Option<String>,
    #[serde(default)]
    pub tls_mode: TlsMode,
    #[serde(default)]
    pub tls_ca_cert_path: Option<String>,
    #[serde(default)]
    pub ssh_tunnel: Option<SshTunnelConfig>,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub env_tag: EnvironmentTag,
    #[serde(default)]
    pub folder: Option<String>,
    #[serde(default)]
    pub color_hex: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl ConnectionConfig {
    pub fn new(
        name: impl Into<String>,
        engine: EngineKind,
        host: impl Into<String>,
        username: impl Into<String>,
    ) -> Self {
        let now = Utc::now();
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            engine,
            host: host.into(),
            port: engine.default_port(),
            username: username.into(),
            default_database: None,
            tls_mode: TlsMode::default(),
            tls_ca_cert_path: None,
            ssh_tunnel: None,
            read_only: false,
            env_tag: EnvironmentTag::default(),
            folder: None,
            color_hex: None,
            created_at: now,
            updated_at: now,
        }
    }
}

/// Runtime-only credential container retrieved from the OS Keyring.
/// Deliberately does NOT implement `Serialize` or `Deserialize` and redacts values in `Debug`.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ConnectionSecrets {
    pub db_password: Option<String>,
    pub ssh_password: Option<String>,
    pub ssh_key_passphrase: Option<String>,
}

impl ConnectionSecrets {
    pub fn is_empty(&self) -> bool {
        self.db_password.is_none()
            && self.ssh_password.is_none()
            && self.ssh_key_passphrase.is_none()
    }
}

impl fmt::Debug for ConnectionSecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnectionSecrets")
            .field("db_password", &self.db_password.as_ref().map(|_| "[REDACTED]"))
            .field(
                "ssh_password",
                &self.ssh_password.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "ssh_key_passphrase",
                &self.ssh_key_passphrase.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}
