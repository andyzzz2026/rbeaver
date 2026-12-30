//! Main DBeaver-inspired RBeaver Desktop Shell using `gpui-component` `DockArea`.

use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::{Disableable as _, StyledExt as _};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::dialog::Dialog;
use gpui_kit::component::dock::{
    DockArea, DockLayout, DockPlacement, DockSkin, PanelStyle, panel_handle,
};
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::select::{SearchableVec, Select, SelectEvent, SelectState};
use gpui_kit::component::theme::{ActiveTheme as _, ThemeMode};
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::*;
use uuid::Uuid;

use crate::connection_dialog::ConnectionDialogView;
use crate::navigator::NavigatorPanel;
use crate::object_viewer::DatabaseObjectViewerPanel;
use crate::pipeline::format_process_elapsed;
use crate::sql_editor::SqlEditorPanel;
use crate::state::{
    AppState, AppStateEvent, ConnectionDialogMode, PendingTxnAction, engine_short_badge,
    env_tag_badge, env_tag_color, local_timezone_label,
};
use crate::table_designer::TableDesignerPanel;
use crate::tokio_bridge::TokioBridge;
use crate::ui::components::{badge_pill, badge_pill_with_icon};
use crate::ui::theme::UiTokens;
use crate::workspace_panels::WelcomePanel;
use rbeaver_storage::LocalStore;

pub struct RBeaverShell {
    app_state: Entity<AppState>,
    dock_area: Entity<DockArea>,
    _dock_skin: Rc<DockSkin>,
    db_select_state: Entity<SelectState<SearchableVec<SharedString>>>,
    last_db_items: Vec<SharedString>,
    last_selected_db: Option<SharedString>,
    sql_tab_counter: usize,
    timezone_label: SharedString,
    open_table_tabs: HashMap<(Uuid, String, Option<String>, String), WeakEntity<TableDesignerPanel>>,
    open_db_viewer_tabs: HashMap<(Uuid, String, Option<String>), WeakEntity<DatabaseObjectViewerPanel>>,
    _subscriptions: Vec<Subscription>,
}

impl RBeaverShell {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let app_state = cx.new(|_| AppState::new());
        let (dock_area, dock_skin) = DockSkin::dock_area("rbeaver-main-dock", Some(1), window, cx);
        dock_skin.set_panel_style(PanelStyle::TabBar, cx);
        dock_skin.set_close_button_visible(true, cx);

        let navigator_panel = cx.new(|cx| NavigatorPanel::new(app_state.clone(), window, cx));
        let welcome_panel = cx.new(|cx| WelcomePanel::new(app_state.clone(), cx));

        let nav_handle = panel_handle(navigator_panel);
        let welcome_handle = panel_handle(welcome_panel);

        dock_area.update(cx, |area, cx| {
            area.set_dock(
                DockPlacement::Left,
                DockLayout::tabs().panel_view(nav_handle, cx),
                window,
                cx,
            );
            area.set_dock_size(DockPlacement::Left, px(280.0), window, cx);
            area.set_dock_collapsible(DockPlacement::Left, true, window, cx);
            area.set_center(
                DockLayout::tabs().panel_view(welcome_handle, cx),
                window,
                cx,
            );
        });

        let db_select_state = cx.new(|cx| {
            SelectState::new(SearchableVec::new(Vec::<SharedString>::new()), None, window, cx)
                .searchable(true)
        });

        let mut subscriptions = Vec::new();
        subscriptions.push(cx.subscribe(
            &db_select_state,
            |this, _, event: &SelectEvent<SearchableVec<SharedString>>, cx| {
                let SelectEvent::Confirm(Some(db_name)) = event else {
                    return;
                };
                let st = this.app_state.clone();
                let Some(cid) = st.read(cx).active_connection_id else {
                    return;
                };
                let current_db = st
                    .read(cx)
                    .sessions
                    .get(&cid)
                    .and_then(|s| s.active_database.clone());
                if current_db.as_deref() != Some(db_name.as_ref()) {
                    let db = db_name.to_string();
                    this.last_selected_db = Some(db_name.clone());
                    st.update(cx, |s, cx| s.set_active_database(cid, db, cx));
                }
            },
        ));
        subscriptions.push(cx.observe(&app_state, |_, _, cx| cx.notify()));
        subscriptions.push(cx.subscribe_in(
            &app_state,
            window,
            |this, _, event: &AppStateEvent, window, cx| match event {
                AppStateEvent::SessionConnected { .. }
                | AppStateEvent::SessionDisconnected(_)
                | AppStateEvent::ActiveSelectionChanged => {
                    this.sync_db_select(window, cx);
                }
                AppStateEvent::OpenConnectionDialog(mode) => {
                    ConnectionDialogView::open(this.app_state.clone(), mode.clone(), window, cx);
                }
                AppStateEvent::RequestDeleteConnection(conn_id) => {
                    this.confirm_delete_connection(*conn_id, window, cx);
                }
                AppStateEvent::OpenSqlEditor {
                    connection_id,
                    database,
                } => {
                    this.open_sql_editor_tab(*connection_id, database.clone(), window, cx);
                }
                AppStateEvent::OpenObjectViewer {
                    connection_id,
                    database,
                    schema,
                    object_name,
                } => {
                    this.open_object_viewer_tab(
                        *connection_id,
                        database.clone(),
                        schema.clone(),
                        object_name.clone(),
                        window,
                        cx,
                    );
                }
                AppStateEvent::ConfirmUncommittedTransaction {
                    connection_id,
                    action,
                } => {
                    this.confirm_uncommitted_transaction(
                        *connection_id,
                        Some(*action),
                        None,
                        window,
                        cx,
                    );
                }
                AppStateEvent::PromptUncommittedOnTabClose {
                    connection_id,
                    panel,
                } => {
                    this.confirm_uncommitted_transaction(
                        *connection_id,
                        None,
                        Some(panel.clone()),
                        window,
                        cx,
                    );
                }
                _ => {}
            },
        ));

        // Start the unified DB operation pipeline event pump and load saved connections.
        app_state.update(cx, |state, cx| {
            state.start_pipeline_pump(cx);
            state.load_connections(cx);
        });

        // Restore saved theme preference off-thread (defaults to Light Mode if unset).
        let theme_rx = TokioBridge::spawn_blocking(|| {
            let store = LocalStore::open_default()?;
            store.get_setting("theme_mode")
        });
        let app_state_theme = app_state.clone();
        cx.spawn_in(window, async move |_, cx| {
            if let Ok(Ok(Some(mode_str))) = theme_rx.await
                && mode_str.eq_ignore_ascii_case("dark")
            {
                let _ = app_state_theme.update(cx, |state, cx| {
                    state.set_theme_mode(ThemeMode::Dark, false, cx);
                });
            }
        })
        .detach();

        // Restore any auto-saved SQL script tabs from previous sessions off-thread.
        let scripts_rx = TokioBridge::spawn_blocking(|| {
            let store = LocalStore::open_default()?;
            store.list_scripts(None)
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(scripts)) = scripts_rx.await else {
                return;
            };
            if scripts.is_empty() {
                return;
            }
            let _ = this.update_in(cx, |shell, window, cx| {
                // Keep at most 12 recent non-empty drafts on startup to stay memory-light
                for script in scripts
                    .into_iter()
                    .filter(|s| !s.sql.trim().is_empty())
                    .take(12)
                {
                    if let Some(num) = script
                        .name
                        .strip_prefix("Script-")
                        .and_then(|n| n.parse::<usize>().ok())
                    {
                        shell.sql_tab_counter = shell.sql_tab_counter.max(num);
                    }
                    let app_state = shell.app_state.clone();
                    let panel =
                        cx.new(|cx| SqlEditorPanel::from_saved_script(app_state, script, window, cx));
                    let handle = panel_handle(panel);
                    shell.dock_area.update(cx, |area, cx| {
                        area.add_panel_view(handle, DockPlacement::Center, None, window, cx);
                    });
                }
            });
        })
        .detach();

        Self {
            app_state,
            dock_area,
            _dock_skin: dock_skin,
            db_select_state,
            last_db_items: Vec::new(),
            last_selected_db: None,
            sql_tab_counter: 0,
            timezone_label: local_timezone_label().into(),
            open_table_tabs: HashMap::new(),
            open_db_viewer_tabs: HashMap::new(),
            _subscriptions: subscriptions,
        }
    }

    fn sync_db_select(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (items, selected): (Vec<SharedString>, Option<SharedString>) = {
            let st = self.app_state.read(cx);
            if let Some(session) = st.active_session() {
                (
                    session
                        .databases
                        .iter()
                        .map(|d| SharedString::from(d.name.clone()))
                        .collect(),
                    session.active_database.clone().map(SharedString::from),
                )
            } else {
                (Vec::new(), None)
            }
        };

        let items_changed = items != self.last_db_items;
        if items_changed {
            self.last_db_items = items.clone();
            self.db_select_state.update(cx, |sel, cx| {
                sel.set_items(SearchableVec::new(items), window, cx);
            });
        }

        if items_changed || selected != self.last_selected_db {
            self.last_selected_db = selected.clone();
            self.db_select_state.update(cx, |sel, cx| match selected {
                Some(ref db) => sel.set_selected_value(db, window, cx),
                None => sel.set_selected_index(None, window, cx),
            });
        }
    }

    fn confirm_delete_connection(
        &mut self,
        conn_id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = self
            .app_state
            .read(cx)
            .find_connection(conn_id)
            .map(|c| c.name.clone())
            .unwrap_or_else(|| "this connection".to_owned());
        let app_state = self.app_state.clone();

        window.open_alert_dialog(cx, move |alert, _, _| {
            let st = app_state.clone();
            alert
                .title("Delete Connection")
                .description(format!(
                    "Delete '{name}' from local storage and remove its credentials from OS Keyring?"
                ))
                .show_cancel(true)
                .ok_text("Delete")
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, _, cx| {
                    st.update(cx, |s, cx| s.delete_connection(conn_id, cx));
                    true
                })
        });
    }

    fn confirm_uncommitted_transaction(
        &mut self,
        conn_id: Uuid,
        action: Option<PendingTxnAction>,
        reopen_panel: Option<Entity<SqlEditorPanel>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (conn_name, pending_stmts, pending_rows) = {
            let st = self.app_state.read(cx);
            let name = st
                .find_connection(conn_id)
                .map(|c| c.name.clone())
                .unwrap_or_else(|| "this connection".to_owned());
            let (stmts, rows) = st
                .sessions
                .get(&conn_id)
                .map(|s| (s.txn.pending_statements, s.txn.pending_affected_rows))
                .unwrap_or((0, 0));
            (name, stmts, rows)
        };

        let context_label = match (&action, &reopen_panel) {
            (Some(PendingTxnAction::Disconnect), _) => {
                format!("before disconnecting '{conn_name}'")
            }
            (Some(PendingTxnAction::SwitchToAutoCommit), _) => {
                format!("before switching '{conn_name}' to Auto-Commit")
            }
            (_, Some(_)) => format!("after closing a tab on '{conn_name}'"),
            (None, None) => format!("on '{conn_name}'"),
        };

        let summary_line = if pending_stmts > 0 {
            format!(
                "{pending_stmts} uncommitted statement(s) ({pending_rows} affected row(s)) are pending {context_label}."
            )
        } else {
            format!("An open manual transaction is active {context_label}.")
        };

        let app_state = self.app_state.clone();
        let dock_area = self.dock_area.clone();

        window.open_dialog(cx, move |dialog: Dialog, _window, cx| {
            let theme = cx.theme();
            let warn_color = UiTokens::warn_amber(theme);
            let muted = theme.muted_foreground;
            let st_commit = app_state.clone();
            let st_rollback = app_state.clone();
            let dock_cancel = dock_area.clone();
            let panel_cancel = reopen_panel.clone();
            let cancel_label = if reopen_panel.is_some() {
                "Cancel & Reopen Tab"
            } else {
                "Cancel"
            };

            dialog
                .title("Uncommitted Transaction")
                .w(px(500.0))
                .overlay(true)
                .overlay_closable(false)
                .child(
                    v_flex()
                        .w_full()
                        .gap(px(14.0))
                        .p(px(4.0))
                        .child(
                            h_flex()
                                .gap(px(10.0))
                                .items_start()
                                .p(px(10.0))
                                .rounded(px(6.0))
                                .border_1()
                                .border_color(warn_color.opacity(0.45))
                                .bg(warn_color.opacity(0.10))
                                .child(
                                    Icon::new(LucideIcon::TriangleAlert)
                                        .small()
                                        .text_color(warn_color),
                                )
                                .child(
                                    v_flex()
                                        .gap(px(4.0))
                                        .child(Label::new(summary_line.clone()).text_sm())
                                        .child(
                                            Label::new(
                                                "Choose Commit to save your changes permanently, or Rollback to discard them.",
                                            )
                                            .text_xs()
                                            .text_color(muted),
                                        ),
                                ),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .justify_end()
                                .gap(px(8.0))
                                .child(
                                    Button::new("txn-prompt-cancel")
                                        .small()
                                        .ghost()
                                        .label(cancel_label)
                                        .on_click(move |_, window, cx| {
                                            if let Some(panel) = &panel_cancel {
                                                let handle = panel_handle(panel.clone());
                                                dock_cancel.update(cx, |area, cx| {
                                                    area.add_panel_view(
                                                        handle,
                                                        DockPlacement::Center,
                                                        None,
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            }
                                            window.close_dialog(cx);
                                        }),
                                )
                                .child(
                                    Button::new("txn-prompt-rollback")
                                        .small()
                                        .danger()
                                        .icon(Icon::new(LucideIcon::RotateCcw).xsmall())
                                        .label("Rollback")
                                        .on_click(move |_, window, cx| {
                                            st_rollback.update(cx, |s, cx| {
                                                s.rollback_and_then(conn_id, action, cx);
                                            });
                                            window.close_dialog(cx);
                                        }),
                                )
                                .child(
                                    Button::new("txn-prompt-commit")
                                        .small()
                                        .primary()
                                        .icon(Icon::new(LucideIcon::Check).xsmall())
                                        .label("Commit")
                                        .on_click(move |_, window, cx| {
                                            st_commit.update(cx, |s, cx| {
                                                s.commit_and_then(conn_id, action, cx);
                                            });
                                            window.close_dialog(cx);
                                        }),
                                ),
                        ),
                )
        });
    }

    fn open_sql_editor_tab(
        &mut self,
        connection_id: Option<Uuid>,
        database: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sql_tab_counter += 1;
        let idx = self.sql_tab_counter;
        let script_name = format!("Script-{idx}");
        let app_state = self.app_state.clone();

        let panel = cx.new(|cx| {
            SqlEditorPanel::new_script(
                app_state,
                script_name,
                connection_id,
                database,
                window,
                cx,
            )
        });
        let handle = panel_handle(panel);
        self.dock_area.update(cx, |area, cx| {
            area.add_panel_view(handle, DockPlacement::Center, None, window, cx);
        });
    }

    fn open_object_viewer_tab(
        &mut self,
        connection_id: Uuid,
        database: String,
        schema: Option<String>,
        object_name: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_table_tabs.retain(|_, w| w.upgrade().is_some());
        self.open_db_viewer_tabs
            .retain(|_, w| w.upgrade().is_some());

        let app_state = self.app_state.clone();
        let handle = match object_name {
            Some(table) => {
                let key = (connection_id, database.clone(), schema.clone(), table.clone());
                if let Some(existing) = self.open_table_tabs.get(&key).and_then(|w| w.upgrade()) {
                    panel_handle(existing)
                } else {
                    let panel = cx.new(|cx| {
                        TableDesignerPanel::new(
                            app_state,
                            connection_id,
                            database,
                            schema,
                            table,
                            window,
                            cx,
                        )
                    });
                    self.open_table_tabs.insert(key, panel.downgrade());
                    panel_handle(panel)
                }
            }
            None => {
                let key = (connection_id, database.clone(), schema.clone());
                if let Some(existing) = self
                    .open_db_viewer_tabs
                    .get(&key)
                    .and_then(|w| w.upgrade())
                {
                    panel_handle(existing)
                } else {
                    let panel = cx.new(|cx| {
                        DatabaseObjectViewerPanel::new(
                            app_state,
                            connection_id,
                            database,
                            schema,
                            window,
                            cx,
                        )
                    });
                    self.open_db_viewer_tabs.insert(key, panel.downgrade());
                    panel_handle(panel)
                }
            }
        };
        self.dock_area.update(cx, |area, cx| {
            area.add_panel_view(handle, DockPlacement::Center, None, window, cx);
        });
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;

        let state = self.app_state.read(cx);
        let active_conn = state.active_connection().cloned();
        let active_session = state.active_session();
        let active_conn_id = state.active_connection_id;
        let is_connected = active_session.is_some();
        let auto_commit = active_session.map(|s| s.auto_commit()).unwrap_or(true);
        let has_uncommitted = active_session
            .map(|s| s.txn.has_uncommitted())
            .unwrap_or(false);
        let pending_statements = active_session
            .map(|s| s.txn.pending_statements)
            .unwrap_or(0);
        let can_commit_or_rollback = is_connected && (!auto_commit || has_uncommitted);
        let active_db_label: SharedString = active_session
            .and_then(|s| s.active_database.clone())
            .unwrap_or_else(|| "Select DB".to_owned())
            .into();

        let conn_dropdown_label: SharedString = match &active_conn {
            Some(c) => format!("{} ({})", c.name, engine_short_badge(c.engine)).into(),
            None => "No Connection".into(),
        };

        let app_state_for_conn_menu = self.app_state.clone();
        let dock_area = self.dock_area.clone();

        let env_badge = active_conn.as_ref().map(|c| {
            let color = env_tag_color(c.env_tag, theme.is_dark());
            badge_pill(env_tag_badge(c.env_tag), color)
        });

        let ro_badge = active_conn
            .as_ref()
            .filter(|c| c.read_only)
            .map(|_| badge_pill_with_icon(LucideIcon::Lock, "RO", UiTokens::muted_dim(theme)));

        h_flex()
            .h(px(40.0))
            .px(px(10.0))
            .gap(px(6.0))
            .items_center()
            .bg(theme.sidebar)
            .border_b_1()
            .border_color(border)
            // Left: Sidebar toggle + New Connection + New SQL
            .child(
                Button::new("tb-toggle-sidebar")
                    .ghost()
                    .small()
                    .icon(Icon::new(LucideIcon::PanelLeft).small())
                    .tooltip("Toggle Connections Navigator")
                    .on_click(move |_, window, cx| {
                        dock_area.update(cx, |area, cx| {
                            area.toggle_dock(DockPlacement::Left, window, cx);
                        });
                    }),
            )
            .child(
                Button::new("tb-new-conn")
                    .small()
                    .primary()
                    .icon(Icon::new(LucideIcon::Plus).small())
                    .label("Connection")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.app_state.update(cx, |s, cx| {
                            s.request_open_connection_dialog(ConnectionDialogMode::Create, cx);
                        });
                    })),
            )
            .child(
                Button::new("tb-new-sql")
                    .small()
                    .icon(Icon::new(LucideIcon::Terminal).small())
                    .label("New SQL")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.app_state.update(cx, |s, cx| {
                            s.request_open_sql_editor(None, None, cx);
                        });
                    })),
            )
            .child(div().w(px(1.0)).h(px(18.0)).bg(border).mx(px(4.0)))
            // Active Connection dropdown
            .child(
                Button::new("tb-active-conn")
                    .small()
                    .icon(Icon::new(LucideIcon::Server).small())
                    .label(conn_dropdown_label)
                    .dropdown_menu(move |mut menu: PopupMenu, _window, cx| {
                        let st = app_state_for_conn_menu.clone();
                        let conns = st.read(cx).connections.clone();
                        let current = st.read(cx).active_connection_id;
                        if conns.is_empty() {
                            menu = menu.item(
                                PopupMenuItem::new("New Connection...")
                                    .icon(Icon::new(LucideIcon::Plus).small())
                                    .on_click(move |_, _, cx| {
                                        st.update(cx, |s, cx| {
                                            s.request_open_connection_dialog(
                                                ConnectionDialogMode::Create,
                                                cx,
                                            );
                                        });
                                    }),
                            );
                        } else {
                            for c in conns {
                                let cid = c.id;
                                let is_cur = current == Some(cid);
                                let connected = st.read(cx).is_connected(cid);
                                let st_click = st.clone();
                                let label = if connected {
                                    format!("● {} ({})", c.name, engine_short_badge(c.engine))
                                } else {
                                    format!("○ {} ({})", c.name, engine_short_badge(c.engine))
                                };
                                menu = menu.item(
                                    PopupMenuItem::new(label)
                                        .checked(is_cur)
                                        .on_click(move |_, _, cx| {
                                            st_click.update(cx, |s, cx| {
                                                s.set_active_connection(Some(cid), cx);
                                                if !s.is_connected(cid) {
                                                    s.connect(cid, cx);
                                                }
                                            });
                                        }),
                                );
                            }
                        }
                        menu
                    }),
            )
            // Active Database / Schema dropdown (searchable)
            .child(
                Select::new(&self.db_select_state)
                    .small()
                    .disabled(!is_connected)
                    .icon(Icon::new(LucideIcon::Database).small())
                    .placeholder(active_db_label)
                    .search_placeholder("Filter database...")
                    .highlight_matches(true)
                    .menu_width(px(240.0))
                    .menu_max_h(px(320.0))
                    .empty(|_, _| {
                        div()
                            .px(px(10.0))
                            .py(px(8.0))
                            .text_xs()
                            .child("No matching databases")
                    }),
            )
            .child(div().w(px(1.0)).h(px(18.0)).bg(border).mx(px(4.0)))
            // Transaction Controls (DBeaver style: Commit | Rollback | Auto/Manual)
            .child({
                let commit_label: SharedString = if pending_statements > 0 {
                    format!("Commit ({pending_statements})").into()
                } else {
                    "Commit".into()
                };
                let mut btn = Button::new("tb-txn-commit")
                    .small()
                    .disabled(!can_commit_or_rollback)
                    .icon(Icon::new(LucideIcon::Check).small())
                    .label(commit_label)
                    .tooltip("Commit current transaction")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(cid) = active_conn_id {
                            this.app_state.update(cx, |s, cx| s.commit(cid, cx));
                        }
                    }));
                if has_uncommitted {
                    btn = btn.primary();
                } else {
                    btn = btn.ghost();
                }
                btn
            })
            .child({
                let mut btn = Button::new("tb-txn-rollback")
                    .small()
                    .disabled(!can_commit_or_rollback)
                    .icon(Icon::new(LucideIcon::RotateCcw).small())
                    .label("Rollback")
                    .tooltip("Rollback current transaction")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(cid) = active_conn_id {
                            this.app_state.update(cx, |s, cx| s.rollback(cid, cx));
                        }
                    }));
                if has_uncommitted {
                    btn = btn.danger();
                } else {
                    btn = btn.ghost();
                }
                btn
            })
            .child(
                Button::new("tb-txn-mode")
                    .small()
                    .ghost()
                    .disabled(!is_connected)
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(5.0))
                            .child(
                                div()
                                    .size(px(6.0))
                                    .rounded_full()
                                    .bg(if auto_commit {
                                        UiTokens::ok_green(theme)
                                    } else {
                                        UiTokens::warn_amber(theme)
                                    }),
                            )
                            .child(Label::new(if auto_commit { "Auto" } else { "Manual" }).text_xs()),
                    )
                    .tooltip("Toggle Auto-Commit vs Manual Transaction mode")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(cid) = active_conn_id {
                            this.app_state.update(cx, |s, cx| {
                                s.request_set_auto_commit(cid, !auto_commit, cx);
                            });
                        }
                    })),
            )
            // Right-aligned environment & read-only badges
            .child(
                h_flex()
                    .ml_auto()
                    .items_center()
                    .gap(px(6.0))
                    .children(ro_badge)
                    .children(env_badge),
            )
    }

    fn render_status_bar(&self, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let accent = theme.primary;
        let state = self.app_state.read(cx);

        let profile_text: SharedString = match state.active_connection() {
            Some(c) => {
                if let Some(session) = state.sessions.get(&c.id) {
                    format!(
                        "{} ({}:{}) • {}",
                        c.name, c.host, c.port, session.server_version
                    )
                    .into()
                } else if state.is_connecting(c.id) {
                    format!("{} ({}:{}) • Connecting...", c.name, c.host, c.port).into()
                } else {
                    format!("{} ({}:{}) • Disconnected", c.name, c.host, c.port).into()
                }
            }
            None => "No active profile".into(),
        };

        let process_slot = if let Some(op) = state.operations.current() {
            let elapsed_text: SharedString =
                format_process_elapsed(op.started_at.elapsed()).into();
            let extra = state.operations.extra_count();
            let status_label: SharedString = if extra > 0 {
                format!("{} (+{extra})", op.label).into()
            } else {
                op.label.clone()
            };
            let cancelling = op.cancelling;
            let app_state_cancel = self.app_state.clone();
            let cancel_label: SharedString = if cancelling {
                "Cancelling...".into()
            } else {
                "Cancel".into()
            };

            h_flex()
                .items_center()
                .gap(px(6.0))
                .child(Icon::new(LucideIcon::Activity).xsmall().text_color(accent))
                .child(Label::new(status_label).text_xs().text_color(theme.foreground))
                .child(Label::new(elapsed_text).text_xs().font_medium())
                .child(
                    Button::new("sb-op-cancel")
                        .xsmall()
                        .danger()
                        .disabled(cancelling)
                        .icon(Icon::new(LucideIcon::Square).xsmall())
                        .label(cancel_label)
                        .tooltip("Cancel current database operation")
                        .on_click(move |_, _, cx| {
                            app_state_cancel.update(cx, |s, cx| {
                                s.cancel_current_operation(cx);
                            });
                        }),
                )
        } else {
            let elapsed_text: SharedString = match state.operations.last_elapsed {
                Some(d) => format_process_elapsed(d).into(),
                None => "—".into(),
            };
            h_flex()
                .items_center()
                .gap(px(4.0))
                .child(Icon::new(LucideIcon::Activity).xsmall().text_color(muted))
                .child(Label::new(elapsed_text).text_xs())
        };

        let is_dark = theme.is_dark();
        let theme_icon = if is_dark {
            LucideIcon::Sun
        } else {
            LucideIcon::Moon
        };
        let theme_label = if is_dark { "Light" } else { "Dark" };
        let theme_tooltip = if is_dark {
            "Switch to Light Mode"
        } else {
            "Switch to Dark Mode"
        };
        let app_state_theme = self.app_state.clone();

        h_flex()
            .h(px(26.0))
            .px(px(10.0))
            .gap(px(12.0))
            .items_center()
            .justify_between()
            .bg(theme.sidebar)
            .border_t_1()
            .border_color(border)
            .text_xs()
            .text_color(muted)
            // Left: Active profile + status message
            .child(
                h_flex()
                    .items_center()
                    .gap(px(10.0))
                    .min_w_0()
                    .flex_1()
                    .child(Label::new(profile_text).text_xs().font_medium())
                    .child(Label::new("•").text_xs())
                    .child(
                        Label::new(state.status_message.clone())
                            .text_xs()
                            .truncate(),
                    ),
            )
            // Right: Process Status + Elapsed + Cancel, Timezone, Theme Toggle, Version
            .child(
                h_flex()
                    .items_center()
                    .gap(px(12.0))
                    .flex_shrink_0()
                    .child(process_slot)
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(4.0))
                            .child(Icon::new(LucideIcon::Clock).xsmall().text_color(muted))
                            .child(Label::new(self.timezone_label.clone()).text_xs()),
                    )
                    .child(
                        Button::new("sb-theme-toggle")
                            .xsmall()
                            .ghost()
                            .icon(Icon::new(theme_icon).xsmall())
                            .label(theme_label)
                            .tooltip(theme_tooltip)
                            .on_click(move |_, _, cx| {
                                app_state_theme.update(cx, |s, cx| s.toggle_theme_mode(cx));
                            }),
                    )
                    .child(
                        div()
                            .id("sb-about")
                            .cursor_pointer()
                            .text_xs()
                            .hover(|s| s.text_color(theme.foreground).underline())
                            .child(format!(
                                "{} v{}",
                                rbeaver_storage::APP_NAME,
                                env!("CARGO_PKG_VERSION")
                            ))
                            .on_click(|_, window, cx| {
                                crate::about_dialog::open(window, cx);
                            }),
                    ),
            )
    }
}

impl Render for RBeaverShell {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let bg = theme.background;
        let fg = theme.foreground;

        v_flex()
            .size_full()
            .bg(bg)
            .text_color(fg)
            .child(self.render_toolbar(cx))
            .child(div().flex_1().min_h_0().size_full().child(self.dock_area.clone()))
            .child(self.render_status_bar(cx))
    }
}
