use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use russh::keys::{PrivateKeyWithHashAlg, PublicKeyOrCertificate, load_secret_key};
use russh::{Disconnect, client};
use tokio::io::copy_bidirectional;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::config::{ConnectionSecrets, SshAuthMethod, SshTunnelConfig};
use crate::error::{CoreError, CoreResult};

struct SshClientHandler;

impl client::Handler for SshClientHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        _server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        // Host-key verification (known_hosts prompt) is deferred to UI phases;
        // Phase 02 establishes the Pure-Rust transport tunnel.
        Ok(true)
    }
}

/// Pure-Rust SSH local port-forwarding tunnel (`127.0.0.1:<ephemeral>` -> `remote_host:remote_port`).
///
/// Dropping the tunnel cancels the accept loop and all active forwarded streams
/// so no orphaned sockets or background tasks remain.
pub struct SshTunnel {
    local_addr: SocketAddr,
    remote_host: String,
    remote_port: u16,
    session: Arc<client::Handle<SshClientHandler>>,
    cancel: CancellationToken,
    closed_flag: Arc<AtomicBool>,
    listener_task: Option<JoinHandle<()>>,
}

impl SshTunnel {
    /// Connects to the SSH bastion/jump host, authenticates, binds an ephemeral
    /// local TCP listener on `127.0.0.1:0`, and begins forwarding connections
    /// via SSH `direct-tcpip` to `(remote_host, remote_port)`.
    pub async fn start(
        config: &SshTunnelConfig,
        secrets: &ConnectionSecrets,
        remote_host: &str,
        remote_port: u16,
    ) -> CoreResult<Self> {
        validate_tunnel_params(config, remote_host, remote_port)?;

        let mut ssh_cfg = client::Config::default();
        ssh_cfg.nodelay = true;
        ssh_cfg.keepalive_interval = Some(Duration::from_secs(30));
        ssh_cfg.keepalive_max = 3;

        let mut session = client::connect(
            Arc::new(ssh_cfg),
            (config.host.as_str(), config.port),
            SshClientHandler,
        )
        .await
        .map_err(|e| {
            CoreError::TunnelError(format!(
                "failed to connect to SSH host {}:{}: {e}",
                config.host, config.port
            ))
        })?;

        authenticate(&mut session, config, secrets).await?;

        let listener = TcpListener::bind("127.0.0.1:0").await.map_err(|e| {
            CoreError::TunnelError(format!("failed to bind local tunnel listener: {e}"))
        })?;
        let local_addr = listener.local_addr().map_err(|e| {
            CoreError::TunnelError(format!("failed to read local tunnel address: {e}"))
        })?;

        let session = Arc::new(session);
        let cancel = CancellationToken::new();
        let closed_flag = Arc::new(AtomicBool::new(false));

        let task_session = Arc::clone(&session);
        let task_cancel = cancel.clone();
        let task_closed_flag = Arc::clone(&closed_flag);
        let target_host = remote_host.to_string();
        let target_port = remote_port;

        let listener_task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = task_cancel.cancelled() => {
                        break;
                    }
                    accepted = listener.accept() => {
                        let (mut tcp_stream, peer_addr) = match accepted {
                            Ok(pair) => pair,
                            Err(err) => {
                                tracing::warn!("SSH tunnel listener accept error: {err}");
                                break;
                            }
                        };

                        let _ = tcp_stream.set_nodelay(true);
                        let forward_session = Arc::clone(&task_session);
                        let forward_cancel = task_cancel.clone();
                        let forward_closed = Arc::clone(&task_closed_flag);
                        let forward_host = target_host.clone();

                        tokio::spawn(async move {
                            let channel = match tokio::time::timeout(
                                Duration::from_secs(15),
                                forward_session.channel_open_direct_tcpip(
                                    forward_host,
                                    u32::from(target_port),
                                    peer_addr.ip().to_string(),
                                    u32::from(peer_addr.port()),
                                ),
                            )
                            .await
                            {
                                Ok(Ok(ch)) => ch,
                                Ok(Err(err)) => {
                                    tracing::warn!(
                                        "SSH direct-tcpip open failed for {peer_addr}: {err}"
                                    );
                                    if forward_session.is_closed() {
                                        forward_closed.store(true, Ordering::Release);
                                    }
                                    return;
                                }
                                Err(_) => {
                                    tracing::warn!(
                                        "SSH direct-tcpip open timed out after 15s for {peer_addr}"
                                    );
                                    if forward_session.is_closed() {
                                        forward_closed.store(true, Ordering::Release);
                                    }
                                    return;
                                }
                            };

                            let mut channel_stream = channel.into_stream();
                            tokio::select! {
                                _ = forward_cancel.cancelled() => {}
                                res = copy_bidirectional(&mut tcp_stream, &mut channel_stream) => {
                                    if let Err(err) = res {
                                        tracing::debug!(
                                            "SSH tunnel stream closed for {peer_addr}: {err}"
                                        );
                                        if forward_session.is_closed() {
                                            forward_closed.store(true, Ordering::Release);
                                        }
                                    }
                                }
                            }
                        });
                    }
                }
            }
            task_closed_flag.store(true, Ordering::Release);
        });

        Ok(Self {
            local_addr,
            remote_host: remote_host.to_string(),
            remote_port,
            session,
            cancel,
            closed_flag,
            listener_task: Some(listener_task),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn local_host(&self) -> &'static str {
        "127.0.0.1"
    }

    pub fn local_port(&self) -> u16 {
        self.local_addr.port()
    }

    pub fn remote_host(&self) -> &str {
        &self.remote_host
    }

    pub fn remote_port(&self) -> u16 {
        self.remote_port
    }

    /// Returns a lock-free handle reflecting whether this SSH tunnel has closed.
    pub fn closed_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.closed_flag)
    }

    /// Returns `true` if the local listener stopped or the underlying SSH session closed.
    pub fn is_closed(&self) -> bool {
        self.closed_flag.load(Ordering::Acquire)
            || self.cancel.is_cancelled()
            || self.session.is_closed()
    }

    /// Gracefully stops the local listener and disconnects the SSH session.
    pub async fn close(mut self) -> CoreResult<()> {
        self.closed_flag.store(true, Ordering::Release);
        self.cancel.cancel();
        if let Some(handle) = self.listener_task.take() {
            handle.abort();
            let _ = handle.await;
        }
        let _ = self
            .session
            .disconnect(Disconnect::ByApplication, "RBeaver SSH tunnel closed", "en")
            .await;
        Ok(())
    }
}

impl Drop for SshTunnel {
    fn drop(&mut self) {
        self.closed_flag.store(true, Ordering::Release);
        self.cancel.cancel();
        if let Some(handle) = self.listener_task.take() {
            handle.abort();
        }
    }
}

fn validate_tunnel_params(
    config: &SshTunnelConfig,
    remote_host: &str,
    remote_port: u16,
) -> CoreResult<()> {
    if config.host.trim().is_empty() {
        return Err(CoreError::InvalidConfig(
            "SSH tunnel host cannot be empty".to_string(),
        ));
    }
    if config.port == 0 {
        return Err(CoreError::InvalidConfig(
            "SSH tunnel port must be greater than 0".to_string(),
        ));
    }
    if config.username.trim().is_empty() {
        return Err(CoreError::InvalidConfig(
            "SSH tunnel username cannot be empty".to_string(),
        ));
    }
    if remote_host.trim().is_empty() {
        return Err(CoreError::InvalidConfig(
            "SSH tunnel remote target host cannot be empty".to_string(),
        ));
    }
    if remote_port == 0 {
        return Err(CoreError::InvalidConfig(
            "SSH tunnel remote target port must be greater than 0".to_string(),
        ));
    }
    Ok(())
}

async fn authenticate(
    session: &mut client::Handle<SshClientHandler>,
    config: &SshTunnelConfig,
    secrets: &ConnectionSecrets,
) -> CoreResult<()> {
    match &config.auth {
        SshAuthMethod::Password => {
            let password = secrets.ssh_password.as_deref().ok_or_else(|| {
                CoreError::AuthenticationFailed(
                    "SSH password authentication selected but no password provided".to_string(),
                )
            })?;
            let auth_res = session
                .authenticate_password(&config.username, password)
                .await
                .map_err(|e| {
                    CoreError::AuthenticationFailed(format!("SSH password auth error: {e}"))
                })?;
            if !auth_res.success() {
                return Err(CoreError::AuthenticationFailed(format!(
                    "SSH password authentication rejected for user '{}'",
                    config.username
                )));
            }
        }
        SshAuthMethod::PrivateKey {
            path,
            has_passphrase,
        } => {
            if path.trim().is_empty() {
                return Err(CoreError::InvalidConfig(
                    "SSH private key path cannot be empty".to_string(),
                ));
            }
            let key_path = PathBuf::from(path);
            let passphrase = if *has_passphrase {
                secrets.ssh_key_passphrase.clone()
            } else {
                None
            };

            let key_pair = tokio::task::spawn_blocking(move || {
                load_secret_key(&key_path, passphrase.as_deref())
            })
            .await
            .map_err(|e| {
                CoreError::TunnelError(format!("failed to join SSH key loading task: {e}"))
            })?
            .map_err(|e| {
                CoreError::AuthenticationFailed(format!("failed to load SSH private key: {e}"))
            })?;

            let hash_alg = session
                .best_supported_rsa_hash()
                .await
                .map_err(|e| {
                    CoreError::TunnelError(format!("failed to query SSH RSA hash support: {e}"))
                })?
                .flatten();

            let auth_res = session
                .authenticate_publickey(
                    &config.username,
                    PrivateKeyWithHashAlg::new(Arc::new(key_pair), hash_alg),
                )
                .await
                .map_err(|e| {
                    CoreError::AuthenticationFailed(format!("SSH public key auth error: {e}"))
                })?;

            if !auth_res.success() {
                return Err(CoreError::AuthenticationFailed(format!(
                    "SSH public key authentication rejected for user '{}'",
                    config.username
                )));
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_empty_host_and_port() {
        let mut cfg = SshTunnelConfig::with_password("", "ubuntu");
        assert!(validate_tunnel_params(&cfg, "127.0.0.1", 3306).is_err());

        cfg.host = "bastion.example.com".to_string();
        cfg.port = 0;
        assert!(validate_tunnel_params(&cfg, "127.0.0.1", 3306).is_err());

        cfg.port = 22;
        assert!(validate_tunnel_params(&cfg, "", 3306).is_err());
        assert!(validate_tunnel_params(&cfg, "127.0.0.1", 0).is_err());
        assert!(validate_tunnel_params(&cfg, "127.0.0.1", 3306).is_ok());
    }
}
