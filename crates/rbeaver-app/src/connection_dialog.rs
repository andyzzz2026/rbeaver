//! Connection Manager modal dialog (Create / Edit / Duplicate / Test Connection).

use std::time::Instant;

use chrono::Utc;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::Disableable as _;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::Dialog;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::*;
use rbeaver_core::{
    ConnectionConfig, ConnectionSecrets, EngineKind, EnvironmentTag, SshAuthMethod,
    SshTunnelConfig, TlsMode,
};
use rbeaver_storage::{KeyringSecretStore, SecretStore};
use uuid::Uuid;

use crate::state::{
    AppState, ConnectionDialogMode, driver_for_engine, duplicate_connection_config, env_tag_badge,
    env_tag_color,
};
use crate::tokio_bridge::TokioBridge;
use crate::ui::theme::UiTokens;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DialogTab {
    General,
    SshTunnel,
    SslTls,
    Safety,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SshAuthKind {
    Password,
    PrivateKey,
}

#[derive(Debug, Clone)]
enum TestStatus {
    Idle,
    Running,
    Success { latency_ms: u64, version: String },
    Error(String),
}

pub struct ConnectionDialogView {
    app_state: Entity<AppState>,
    editing_id: Option<Uuid>,
    created_at: chrono::DateTime<Utc>,
    title: SharedString,
    active_tab: DialogTab,

    // Form state
    engine: EngineKind,
    name_input: Entity<InputState>,
    host_input: Entity<InputState>,
    port_input: Entity<InputState>,
    username_input: Entity<InputState>,
    password_input: Entity<InputState>,
    database_input: Entity<InputState>,

    // SSH Tunnel
    ssh_enabled: bool,
    ssh_host_input: Entity<InputState>,
    ssh_port_input: Entity<InputState>,
    ssh_user_input: Entity<InputState>,
    ssh_auth_kind: SshAuthKind,
    ssh_password_input: Entity<InputState>,
    ssh_key_path_input: Entity<InputState>,
    ssh_passphrase_input: Entity<InputState>,

    // SSL / TLS
    tls_mode: TlsMode,
    tls_ca_cert_input: Entity<InputState>,

    // Safety
    env_tag: EnvironmentTag,
    read_only: bool,

    // Async test & validation
    test_status: TestStatus,
    validation_error: Option<SharedString>,
}

impl ConnectionDialogView {
    pub fn open(
        app_state: Entity<AppState>,
        mode: ConnectionDialogMode,
        window: &mut Window,
        cx: &mut App,
    ) {
        let dialog_view = cx.new(|cx| Self::new(app_state.clone(), mode, window, cx));
        let title = dialog_view.read(cx).title.clone();

        window.open_dialog(cx, move |dialog: Dialog, _window, _cx| {
            dialog
                .title(title.clone())
                .w(px(620.0))
                .overlay(true)
                .overlay_closable(false)
                .child(dialog_view.clone())
        });
    }

    fn new(
        app_state: Entity<AppState>,
        mode: ConnectionDialogMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (editing_id, base_cfg, title, load_secrets_from) = match mode {
            ConnectionDialogMode::Create => (
                None,
                ConnectionConfig::new("", EngineKind::MySql, "127.0.0.1", "root"),
                SharedString::from("New Connection"),
                None,
            ),
            ConnectionDialogMode::Edit(cfg) => {
                let id = cfg.id;
                let title: SharedString = format!("Edit Connection — {}", cfg.name).into();
                (Some(id), cfg, title, Some(id))
            }
            ConnectionDialogMode::Duplicate(src) => {
                let dup = duplicate_connection_config(&src);
                let title: SharedString = format!("Duplicate Connection — {}", src.name).into();
                (None, dup, title, Some(src.id))
            }
        };

        let name_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("e.g. Local MySQL or Staging Postgres")
                .default_value(base_cfg.name.clone())
        });
        let host_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("127.0.0.1")
                .default_value(base_cfg.host.clone())
        });
        let port_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("3306")
                .default_value(base_cfg.port.to_string())
        });
        let username_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("root / postgres")
                .default_value(base_cfg.username.clone())
        });
        let password_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Database password (stored in OS Keyring)")
                .masked(true)
        });
        let database_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Optional default database")
                .default_value(base_cfg.default_database.clone().unwrap_or_default())
        });

        let (ssh_enabled, ssh_host, ssh_port, ssh_user, ssh_auth_kind, ssh_key_path) =
            match &base_cfg.ssh_tunnel {
                Some(ssh) => {
                    let (kind, key_path) = match &ssh.auth {
                        SshAuthMethod::Password => (SshAuthKind::Password, String::new()),
                        SshAuthMethod::PrivateKey { path, .. } => {
                            (SshAuthKind::PrivateKey, path.clone())
                        }
                    };
                    (
                        true,
                        ssh.host.clone(),
                        ssh.port.to_string(),
                        ssh.username.clone(),
                        kind,
                        key_path,
                    )
                }
                None => (
                    false,
                    String::new(),
                    "22".to_owned(),
                    String::new(),
                    SshAuthKind::Password,
                    String::new(),
                ),
            };

        let ssh_host_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("bastion.example.com")
                .default_value(ssh_host)
        });
        let ssh_port_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("22")
                .default_value(ssh_port)
        });
        let ssh_user_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("ubuntu / ec2-user")
                .default_value(ssh_user)
        });
        let ssh_password_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("SSH password (stored in OS Keyring)")
                .masked(true)
        });
        let ssh_key_path_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("C:\\Users\\you\\.ssh\\id_ed25519")
                .default_value(ssh_key_path)
        });
        let ssh_passphrase_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Optional key passphrase")
                .masked(true)
        });

        let tls_ca_cert_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Optional path to CA certificate (.pem / .crt)")
                .default_value(base_cfg.tls_ca_cert_path.clone().unwrap_or_default())
        });

        let view = Self {
            app_state,
            editing_id,
            created_at: base_cfg.created_at,
            title,
            active_tab: DialogTab::General,
            engine: base_cfg.engine,
            name_input: name_input.clone(),
            host_input,
            port_input,
            username_input,
            password_input: password_input.clone(),
            database_input,
            ssh_enabled,
            ssh_host_input,
            ssh_port_input,
            ssh_user_input,
            ssh_auth_kind,
            ssh_password_input: ssh_password_input.clone(),
            ssh_key_path_input,
            ssh_passphrase_input: ssh_passphrase_input.clone(),
            tls_mode: base_cfg.tls_mode,
            tls_ca_cert_input,
            env_tag: base_cfg.env_tag,
            read_only: base_cfg.read_only,
            test_status: TestStatus::Idle,
            validation_error: None,
        };

        // Load existing secrets from OS Keyring off the UI thread when editing/duplicating.
        if let Some(secret_id) = load_secrets_from {
            let rx = TokioBridge::spawn_blocking(move || {
                let keyring = KeyringSecretStore::default();
                keyring.get_secrets(secret_id)
            });

            cx.spawn_in(window, async move |this, cx| {
                let Ok(Ok(secrets)) = rx.await else {
                    return;
                };
                let _ = this.update_in(cx, |view, window, cx| {
                    if let Some(pw) = secrets.db_password {
                        view.password_input.update(cx, |input, cx| {
                            input.set_value(pw, window, cx);
                        });
                    }
                    if let Some(ssh_pw) = secrets.ssh_password {
                        view.ssh_password_input.update(cx, |input, cx| {
                            input.set_value(ssh_pw, window, cx);
                        });
                    }
                    if let Some(passphrase) = secrets.ssh_key_passphrase {
                        view.ssh_passphrase_input.update(cx, |input, cx| {
                            input.set_value(passphrase, window, cx);
                        });
                    }
                    cx.notify();
                });
            })
            .detach();
        }

        view
    }

    fn select_engine(&mut self, engine: EngineKind, window: &mut Window, cx: &mut Context<Self>) {
        let prev_default = self.engine.default_port().to_string();
        let current_port = self.port_input.read(cx).value().trim().to_owned();
        self.engine = engine;
        if current_port.is_empty() || current_port == prev_default {
            let next_port = engine.default_port().to_string();
            self.port_input.update(cx, |input, cx| {
                input.set_value(next_port, window, cx);
            });
        }
        self.test_status = TestStatus::Idle;
        cx.notify();
    }

    fn build_config_and_secrets(
        &self,
        cx: &App,
    ) -> Result<(ConnectionConfig, ConnectionSecrets), String> {
        let host = self.host_input.read(cx).value().trim().to_owned();
        if host.is_empty() {
            return Err("Host is required.".to_owned());
        }

        let port_str = self.port_input.read(cx).value().trim().to_owned();
        let port: u16 = if port_str.is_empty() {
            self.engine.default_port()
        } else {
            port_str
                .parse::<u16>()
                .map_err(|_| format!("Invalid port '{port_str}'. Must be 1–65535."))?
        };
        if port == 0 {
            return Err("Port must be greater than 0.".to_owned());
        }

        let username = self.username_input.read(cx).value().trim().to_owned();
        if username.is_empty() {
            return Err("Username is required.".to_owned());
        }

        let raw_name = self.name_input.read(cx).value().trim().to_owned();
        let name = if raw_name.is_empty() {
            format!("{} @ {host}:{port}", self.engine.display_name())
        } else {
            raw_name
        };

        let db = self.database_input.read(cx).value().trim().to_owned();
        let default_database = if db.is_empty() { None } else { Some(db) };

        let ca_cert = self.tls_ca_cert_input.read(cx).value().trim().to_owned();
        let tls_ca_cert_path = if ca_cert.is_empty() {
            None
        } else {
            Some(ca_cert)
        };

        let db_password = non_empty(self.password_input.read(cx).value().to_string());
        let mut ssh_password = None;
        let mut ssh_key_passphrase = None;

        let ssh_tunnel = if self.ssh_enabled {
            let ssh_host = self.ssh_host_input.read(cx).value().trim().to_owned();
            if ssh_host.is_empty() {
                return Err("SSH Host is required when SSH Tunnel is enabled.".to_owned());
            }
            let ssh_port_str = self.ssh_port_input.read(cx).value().trim().to_owned();
            let ssh_port: u16 = if ssh_port_str.is_empty() {
                22
            } else {
                ssh_port_str
                    .parse::<u16>()
                    .map_err(|_| format!("Invalid SSH port '{ssh_port_str}'."))?
            };
            let ssh_user = self.ssh_user_input.read(cx).value().trim().to_owned();
            if ssh_user.is_empty() {
                return Err("SSH Username is required when SSH Tunnel is enabled.".to_owned());
            }

            let auth = match self.ssh_auth_kind {
                SshAuthKind::Password => {
                    ssh_password = non_empty(self.ssh_password_input.read(cx).value().to_string());
                    SshAuthMethod::Password
                }
                SshAuthKind::PrivateKey => {
                    let key_path = self.ssh_key_path_input.read(cx).value().trim().to_owned();
                    if key_path.is_empty() {
                        return Err(
                            "Private key file path is required for Private Key SSH auth.".to_owned(),
                        );
                    }
                    ssh_key_passphrase =
                        non_empty(self.ssh_passphrase_input.read(cx).value().to_string());
                    SshAuthMethod::PrivateKey {
                        path: key_path,
                        has_passphrase: ssh_key_passphrase.is_some(),
                    }
                }
            };

            Some(SshTunnelConfig {
                host: ssh_host,
                port: ssh_port,
                username: ssh_user,
                auth,
            })
        } else {
            None
        };

        let now = Utc::now();
        let config = ConnectionConfig {
            id: self.editing_id.unwrap_or_else(Uuid::new_v4),
            name,
            engine: self.engine,
            host,
            port,
            username,
            default_database,
            tls_mode: self.tls_mode,
            tls_ca_cert_path,
            ssh_tunnel,
            read_only: self.read_only,
            env_tag: self.env_tag,
            folder: None,
            color_hex: None,
            created_at: if self.editing_id.is_some() {
                self.created_at
            } else {
                now
            },
            updated_at: now,
        };

        let secrets = ConnectionSecrets {
            db_password,
            ssh_password,
            ssh_key_passphrase,
        };

        Ok((config, secrets))
    }

    fn test_connection(&mut self, cx: &mut Context<Self>) {
        self.validation_error = None;
        let (config, secrets) = match self.build_config_and_secrets(cx) {
            Ok(pair) => pair,
            Err(err) => {
                self.validation_error = Some(err.into());
                cx.notify();
                return;
            }
        };

        self.test_status = TestStatus::Running;
        cx.notify();

        let rx = TokioBridge::spawn(async move {
            let started = Instant::now();
            let driver = driver_for_engine(config.engine);
            let version = driver.test_connection(&config, &secrets).await?;
            let latency_ms = started.elapsed().as_millis() as u64;
            Ok::<_, rbeaver_core::CoreError>((latency_ms, version))
        });

        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update(cx, |view, cx| {
                view.test_status = match result {
                    Ok((latency_ms, version)) => TestStatus::Success {
                        latency_ms,
                        version,
                    },
                    Err(err) => TestStatus::Error(err.to_string()),
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.validation_error = None;
        let (config, secrets) = match self.build_config_and_secrets(cx) {
            Ok(pair) => pair,
            Err(err) => {
                self.validation_error = Some(err.into());
                cx.notify();
                return;
            }
        };

        self.app_state.update(cx, |state, cx| {
            state.save_connection(config, secrets, true, cx);
        });
        window.close_dialog(cx);
    }

    fn render_engine_selector(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let engines = [
            (EngineKind::MySql, "MySQL (3306)"),
            (EngineKind::MariaDb, "MariaDB (3306)"),
            (EngineKind::PostgreSql, "PostgreSQL (5432)"),
        ];

        h_flex()
            .gap(px(6.0))
            .items_center()
            .children(engines.into_iter().map(|(kind, label)| {
                let selected = self.engine == kind;
                let mut btn = Button::new(SharedString::from(format!("engine-{}", kind.as_str())))
                    .small()
                    .label(label)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select_engine(kind, window, cx);
                    }));
                btn = if selected { btn.primary() } else { btn.ghost() };
                btn
            }))
    }

    fn render_tab_strip(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let border = cx.theme().border;
        let tabs = [
            (DialogTab::General, "General"),
            (DialogTab::SshTunnel, "SSH Tunnel"),
            (DialogTab::SslTls, "SSL / TLS"),
            (DialogTab::Safety, "Safety"),
        ];

        h_flex()
            .gap(px(4.0))
            .pb(px(8.0))
            .border_b_1()
            .border_color(border)
            .children(tabs.into_iter().map(|(tab, label)| {
                let active = self.active_tab == tab;
                let mut btn = Button::new(SharedString::from(format!("conn-tab-{label}")))
                    .small()
                    .label(label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.active_tab = tab;
                        cx.notify();
                    }));
                btn = if active { btn.primary() } else { btn.ghost() };
                btn
            }))
    }

    fn render_field_row(&self, label: &'static str, control: AnyElement, cx: &App) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        h_flex()
            .items_center()
            .gap(px(12.0))
            .child(
                div()
                    .w(px(130.0))
                    .flex_shrink_0()
                    .child(Label::new(label).text_sm().text_color(muted)),
            )
            .child(div().flex_1().min_w_0().child(control))
            .into_any_element()
    }

    fn render_general_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .gap(px(10.0))
            .child(self.render_field_row(
                "Engine",
                self.render_engine_selector(cx).into_any_element(),
                cx,
            ))
            .child(self.render_field_row(
                "Connection Name",
                Input::new(&self.name_input).small().into_any_element(),
                cx,
            ))
            .child(self.render_field_row(
                "Host & Port",
                h_flex()
                    .gap(px(8.0))
                    .child(div().flex_1().child(Input::new(&self.host_input).small()))
                    .child(div().w(px(90.0)).child(Input::new(&self.port_input).small()))
                    .into_any_element(),
                cx,
            ))
            .child(self.render_field_row(
                "Username",
                Input::new(&self.username_input).small().into_any_element(),
                cx,
            ))
            .child(self.render_field_row(
                "Password",
                Input::new(&self.password_input)
                    .small()
                    .mask_toggle()
                    .into_any_element(),
                cx,
            ))
            .child(self.render_field_row(
                "Default Database",
                Input::new(&self.database_input).small().into_any_element(),
                cx,
            ))
            .into_any_element()
    }

    fn render_ssh_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let enabled = self.ssh_enabled;

        let auth_selector = h_flex()
            .gap(px(6.0))
            .child({
                let btn = Button::new("ssh-auth-password")
                    .small()
                    .label("Password")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.ssh_auth_kind = SshAuthKind::Password;
                        cx.notify();
                    }));
                if self.ssh_auth_kind == SshAuthKind::Password {
                    btn.primary()
                } else {
                    btn.ghost()
                }
            })
            .child({
                let btn = Button::new("ssh-auth-key")
                    .small()
                    .label("Private Key")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.ssh_auth_kind = SshAuthKind::PrivateKey;
                        cx.notify();
                    }));
                if self.ssh_auth_kind == SshAuthKind::PrivateKey {
                    btn.primary()
                } else {
                    btn.ghost()
                }
            });

        let mut col = v_flex().gap(px(10.0)).child(
            h_flex()
                .items_center()
                .justify_between()
                .child(
                    Switch::new("ssh-enable-switch")
                        .checked(enabled)
                        .label("Use SSH Tunnel (Pure-Rust russh)")
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.ssh_enabled = *checked;
                            cx.notify();
                        })),
                ),
        );

        if enabled {
            col = col
                .child(self.render_field_row(
                    "SSH Host & Port",
                    h_flex()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(&self.ssh_host_input).small()),
                        )
                        .child(
                            div()
                                .w(px(90.0))
                                .child(Input::new(&self.ssh_port_input).small()),
                        )
                        .into_any_element(),
                    cx,
                ))
                .child(self.render_field_row(
                    "SSH Username",
                    Input::new(&self.ssh_user_input).small().into_any_element(),
                    cx,
                ))
                .child(self.render_field_row(
                    "Auth Method",
                    auth_selector.into_any_element(),
                    cx,
                ));

            match self.ssh_auth_kind {
                SshAuthKind::Password => {
                    col = col.child(self.render_field_row(
                        "SSH Password",
                        Input::new(&self.ssh_password_input)
                            .small()
                            .mask_toggle()
                            .into_any_element(),
                        cx,
                    ));
                }
                SshAuthKind::PrivateKey => {
                    col = col
                        .child(self.render_field_row(
                            "Private Key Path",
                            Input::new(&self.ssh_key_path_input)
                                .small()
                                .into_any_element(),
                            cx,
                        ))
                        .child(self.render_field_row(
                            "Key Passphrase",
                            Input::new(&self.ssh_passphrase_input)
                                .small()
                                .mask_toggle()
                                .into_any_element(),
                            cx,
                        ));
                }
            }
        } else {
            col = col.child(
                Label::new("Enable SSH Tunnel to connect to databases behind a bastion/jump host.")
                    .text_xs()
                    .text_color(muted),
            );
        }

        col.into_any_element()
    }

    fn render_tls_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let modes = [
            (TlsMode::Disable, "Disabled"),
            (TlsMode::Prefer, "Prefer"),
            (TlsMode::Require, "Require"),
            (TlsMode::VerifyCa, "Verify CA"),
            (TlsMode::VerifyFull, "Verify Full"),
        ];

        let mode_selector = h_flex().gap(px(4.0)).flex_wrap().children(
            modes.into_iter().map(|(mode, label)| {
                let selected = self.tls_mode == mode;
                let mut btn = Button::new(SharedString::from(format!("tls-mode-{label}")))
                    .small()
                    .label(label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.tls_mode = mode;
                        cx.notify();
                    }));
                btn = if selected { btn.primary() } else { btn.ghost() };
                btn
            }),
        );

        v_flex()
            .gap(px(12.0))
            .child(self.render_field_row("TLS Mode", mode_selector.into_any_element(), cx))
            .child(self.render_field_row(
                "CA Certificate",
                Input::new(&self.tls_ca_cert_input)
                    .small()
                    .into_any_element(),
                cx,
            ))
            .child(
                Label::new(
                    "Built-in drivers use Pure-Rust TLS (rustls + webpki-roots). Optional CA path is stored with the profile.",
                )
                .text_xs()
                .text_color(muted),
            )
            .into_any_element()
    }

    fn render_safety_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let tags = [
            EnvironmentTag::Local,
            EnvironmentTag::Dev,
            EnvironmentTag::Staging,
            EnvironmentTag::Production,
        ];

        let is_dark = cx.theme().is_dark();
        let tag_selector = h_flex().gap(px(6.0)).children(tags.into_iter().map(|tag| {
            let selected = self.env_tag == tag;
            let color = env_tag_color(tag, is_dark);
            let mut btn = Button::new(SharedString::from(format!("env-tag-{}", env_tag_badge(tag))))
                .small()
                .label(tag.display_name())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.env_tag = tag;
                    cx.notify();
                }));
            btn = if selected { btn.primary() } else { btn.ghost() };
            h_flex()
                .items_center()
                .gap(px(4.0))
                .child(div().size(px(8.0)).rounded_full().bg(color))
                .child(btn)
        }));

        v_flex()
            .gap(px(14.0))
            .child(self.render_field_row(
                "Environment Tag",
                tag_selector.into_any_element(),
                cx,
            ))
            .child(self.render_field_row(
                "Read-Only Mode",
                Checkbox::new("conn-readonly-checkbox")
                    .checked(self.read_only)
                    .label("Block DML/DDL mutations (INSERT, UPDATE, DELETE, ALTER, DROP)")
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.read_only = *checked;
                        cx.notify();
                    }))
                    .into_any_element(),
                cx,
            ))
            .child(
                Label::new(
                    "Production connections display a red accent bar in the workspace toolbar and enforce read-only / confirmation guards.",
                )
                .text_xs()
                .text_color(muted),
            )
            .into_any_element()
    }

    fn render_feedback(&self, cx: &App) -> Option<AnyElement> {
        let theme = cx.theme();
        let border = theme.border;
        let danger = UiTokens::danger_red(theme);
        let ok = UiTokens::ok_green(theme);
        if let Some(err) = &self.validation_error {
            return Some(
                h_flex()
                    .gap(px(8.0))
                    .items_center()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(danger.opacity(0.5))
                    .bg(danger.opacity(0.10))
                    .child(
                        Icon::new(LucideIcon::CircleAlert)
                            .small()
                            .text_color(danger),
                    )
                    .child(
                        Label::new(err.clone())
                            .text_xs()
                            .text_color(danger),
                    )
                    .into_any_element(),
            );
        }

        match &self.test_status {
            TestStatus::Idle => None,
            TestStatus::Running => Some(
                h_flex()
                    .gap(px(8.0))
                    .items_center()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(border)
                    .child(Icon::new(LucideIcon::Activity).small())
                    .child(Label::new("Testing connection...").text_xs())
                    .into_any_element(),
            ),
            TestStatus::Success {
                latency_ms,
                version,
            } => Some(
                h_flex()
                    .gap(px(8.0))
                    .items_center()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(ok.opacity(0.5))
                    .bg(ok.opacity(0.10))
                    .child(
                        Icon::new(LucideIcon::CircleCheck)
                            .small()
                            .text_color(ok),
                    )
                    .child(
                        Label::new(format!("Connected in {latency_ms} ms — {version}")).text_xs(),
                    )
                    .into_any_element(),
            ),
            TestStatus::Error(err) => Some(
                h_flex()
                    .gap(px(8.0))
                    .items_center()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(danger.opacity(0.5))
                    .bg(danger.opacity(0.10))
                    .child(
                        Icon::new(LucideIcon::CircleAlert)
                            .small()
                            .text_color(danger),
                    )
                    .child(Label::new(format!("Connection failed: {err}")).text_xs())
                    .into_any_element(),
            ),
        }
    }
}

impl Render for ConnectionDialogView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let border = cx.theme().border;
        let tab_body = match self.active_tab {
            DialogTab::General => self.render_general_tab(cx),
            DialogTab::SshTunnel => self.render_ssh_tab(cx),
            DialogTab::SslTls => self.render_tls_tab(cx),
            DialogTab::Safety => self.render_safety_tab(cx),
        };

        let is_testing = matches!(self.test_status, TestStatus::Running);

        v_flex()
            .gap(px(12.0))
            .w_full()
            .child(self.render_tab_strip(cx))
            .child(div().min_h(px(230.0)).py(px(4.0)).child(tab_body))
            .children(self.render_feedback(cx))
            .child(
                h_flex()
                    .pt(px(10.0))
                    .border_t_1()
                    .border_color(border)
                    .items_center()
                    .justify_between()
                    .child(
                        Button::new("conn-test-btn")
                            .label(if is_testing {
                                "Testing..."
                            } else {
                                "Test Connection"
                            })
                            .icon(Icon::new(LucideIcon::Plug).small())
                            .disabled(is_testing)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.test_connection(cx);
                            })),
                    )
                    .child(
                        h_flex()
                            .gap(px(8.0))
                            .child(Button::new("conn-cancel-btn").ghost().label("Cancel").on_click(
                                |_, window, cx| {
                                    window.close_dialog(cx);
                                },
                            ))
                            .child(
                                Button::new("conn-save-btn")
                                    .primary()
                                    .label("Save Connection")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.save(window, cx);
                                    })),
                            ),
                    ),
            )
    }
}

fn non_empty(value: String) -> Option<String> {
    if value.is_empty() {
        None
    } else {
        Some(value)
    }
}
