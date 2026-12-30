//! Database / Schema Object Viewer Panel (Phase 07).
//!
//! Displays left vertical sub-tabs (`Tables`, `Views`, `Indexes`, `Procedures`,
//! `Sequences`, `Triggers`, `Events`, `Source`) for a selected database/schema,
//! with lazy metadata loading, quick filtering, rich table metadata grid,
//! and double-click to open the Table Detail Designer tab.

use std::collections::HashSet;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dock::{BasePanel, Panel, PanelEvent};
use gpui_kit::component::input::{Editor, EditorState, Input, InputEvent, InputState, TabSize};
use gpui_kit::component::label::Label;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::*;
use rbeaver_core::{
    EngineKind, EventInfo, IndexInfo, RoutineInfo, RoutineKind, SequenceInfo, TableInfo,
    TriggerInfo, ViewInfo, format_bytes,
};
use uuid::Uuid;

use crate::pipeline::{RetryPolicy, run_db_op};
use crate::state::AppState;
use crate::ui::theme::UiTokens;
use crate::ui::components::{
    hdr_cell as col_hdr, val_fixed as cell_fixed, val_flex as cell_flex, vertical_nav_item,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DbObjectTab {
    Tables,
    Views,
    Indexes,
    Procedures,
    Sequences,
    Triggers,
    Events,
    Source,
}

impl DbObjectTab {
    fn label(self) -> &'static str {
        match self {
            Self::Tables => "Tables",
            Self::Views => "Views",
            Self::Indexes => "Indexes",
            Self::Procedures => "Procedures",
            Self::Sequences => "Sequences",
            Self::Triggers => "Triggers",
            Self::Events => "Events",
            Self::Source => "Source",
        }
    }

    fn icon(self) -> LucideIcon {
        match self {
            Self::Tables => LucideIcon::Table2,
            Self::Views => LucideIcon::Eye,
            Self::Indexes => LucideIcon::KeyRound,
            Self::Procedures => LucideIcon::FileCode,
            Self::Sequences => LucideIcon::Hash,
            Self::Triggers => LucideIcon::Zap,
            Self::Events => LucideIcon::Clock,
            Self::Source => LucideIcon::CodeXml,
        }
    }

    pub fn tabs_for_engine(engine: EngineKind) -> Vec<Self> {
        match engine {
            EngineKind::MySql => vec![
                Self::Tables,
                Self::Views,
                Self::Indexes,
                Self::Procedures,
                Self::Triggers,
                Self::Events,
                Self::Source,
            ],
            EngineKind::MariaDb => vec![
                Self::Tables,
                Self::Views,
                Self::Indexes,
                Self::Procedures,
                Self::Sequences,
                Self::Triggers,
                Self::Events,
                Self::Source,
            ],
            EngineKind::PostgreSql => vec![
                Self::Tables,
                Self::Views,
                Self::Indexes,
                Self::Procedures,
                Self::Sequences,
                Self::Triggers,
                Self::Source,
            ],
        }
    }
}

/// Center Dock panel inspecting all objects inside a database or schema.
pub struct DatabaseObjectViewerPanel {
    panel_id: Uuid,
    app_state: Entity<AppState>,
    focus_handle: FocusHandle,
    connection_id: Uuid,
    database: String,
    schema: Option<String>,
    engine: EngineKind,

    active_tab: DbObjectTab,
    filter_input: Entity<InputState>,
    filter_text: String,
    source_editor: Entity<EditorState>,
    source_copied: bool,

    // Lazy-loaded object caches
    tables: Option<Vec<TableInfo>>,
    views: Option<Vec<ViewInfo>>,
    indexes: Option<Vec<IndexInfo>>,
    routines: Option<Vec<RoutineInfo>>,
    sequences: Option<Vec<SequenceInfo>>,
    triggers: Option<Vec<TriggerInfo>>,
    events: Option<Vec<EventInfo>>,
    source_ddl: Option<String>,

    selected_row: Option<usize>,
    loading_tabs: HashSet<DbObjectTab>,
    error_message: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PanelEvent> for DatabaseObjectViewerPanel {}

impl Focusable for DatabaseObjectViewerPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for DatabaseObjectViewerPanel {
    fn panel_name(&self) -> &'static str {
        "rbeaver-db-object-viewer"
    }

    fn closable(&self, _cx: &App) -> bool {
        true
    }
}

impl Panel for DatabaseObjectViewerPanel {
    fn tab_name(&self, _cx: &App) -> Option<SharedString> {
        let label = match &self.schema {
            Some(s) => format!("{}.{s}", self.database),
            None => self.database.clone(),
        };
        Some(format!("Objects — {label}").into())
    }

    fn title(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let label = match &self.schema {
            Some(s) => format!("{}.{s}", self.database),
            None => self.database.clone(),
        };
        h_flex()
            .items_center()
            .gap(px(6.0))
            .child(Icon::new(LucideIcon::Database).small())
            .child(Label::new(format!("Objects — {label}")).text_sm())
    }

    fn inner_padding(&self, _cx: &App) -> bool {
        false
    }
}

impl DatabaseObjectViewerPanel {
    pub fn new(
        app_state: Entity<AppState>,
        connection_id: Uuid,
        database: String,
        schema: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let engine = app_state
            .read(cx)
            .find_connection(connection_id)
            .map(|c| c.engine)
            .unwrap_or(EngineKind::MySql);

        let filter_input = cx.new(|cx| InputState::new(window, cx).placeholder("Quick filter..."));
        let source_editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("sql")
                .line_number(true)
                .soft_wrap(false)
                .tab_size(TabSize {
                    tab_size: 2,
                    hard_tabs: false,
                })
                .default_value("-- Loading database DDL...")
        });

        let mut subscriptions = Vec::new();
        subscriptions.push(cx.subscribe(&filter_input, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.filter_text = input.read(cx).value().to_string();
                this.selected_row = None;
                cx.notify();
            }
        }));

        let mut panel = Self {
            panel_id: Uuid::new_v4(),
            app_state,
            focus_handle: cx.focus_handle(),
            connection_id,
            database,
            schema,
            engine,
            active_tab: DbObjectTab::Tables,
            filter_input,
            filter_text: String::new(),
            source_editor,
            source_copied: false,
            tables: None,
            views: None,
            indexes: None,
            routines: None,
            sequences: None,
            triggers: None,
            events: None,
            source_ddl: None,
            selected_row: None,
            loading_tabs: HashSet::new(),
            error_message: None,
            _subscriptions: subscriptions,
        };
        panel.load_tab(DbObjectTab::Tables, window, cx);
        panel
    }

    fn switch_tab(&mut self, tab: DbObjectTab, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_tab == tab {
            return;
        }
        self.active_tab = tab;
        self.selected_row = None;
        self.source_copied = false;
        self.error_message = None;

        let loaded = match tab {
            DbObjectTab::Tables => self.tables.is_some(),
            DbObjectTab::Views => self.views.is_some(),
            DbObjectTab::Indexes => self.indexes.is_some(),
            DbObjectTab::Procedures => self.routines.is_some(),
            DbObjectTab::Sequences => self.sequences.is_some(),
            DbObjectTab::Triggers => self.triggers.is_some(),
            DbObjectTab::Events => self.events.is_some(),
            DbObjectTab::Source => self.source_ddl.is_some(),
        };
        if !loaded {
            self.load_tab(tab, window, cx);
        }
        cx.notify();
    }

    fn load_tab(&mut self, tab: DbObjectTab, window: &mut Window, cx: &mut Context<Self>) {
        if self.loading_tabs.contains(&tab) {
            return;
        }

        self.loading_tabs.insert(tab);
        self.error_message = None;
        cx.notify();

        let app_state = self.app_state.clone();
        let conn_id = self.connection_id;
        let db = self.database.clone();
        let ns = self.schema.clone().unwrap_or_else(|| self.database.clone());
        match tab {
            DbObjectTab::Tables => {
                let db_op = db.clone();
                let ns_op = ns.clone();
                let (_cancel, rx) = run_db_op(
                    &app_state,
                    conn_id,
                    "Loading tables...",
                    Some(db),
                    RetryPolicy::ReconnectAndRetryOnce,
                    None,
                    move |session, _cancel| {
                        let d = db_op.clone();
                        let s = ns_op.clone();
                        async move { session.list_tables_in_db(&d, &s).await }
                    },
                    cx,
                );
                cx.spawn(async move |this, cx| {
                    let (res, _) = rx.await.unwrap_or_else(|_| {
                        (
                            Err(rbeaver_core::CoreError::ConnectionFailed(
                                "Background object load was aborted".to_string(),
                            )),
                            std::time::Duration::ZERO,
                        )
                    });
                    let _ = this.update(cx, |panel, cx| {
                        panel.loading_tabs.remove(&tab);
                        match res {
                            Ok(rows) => panel.tables = Some(rows),
                            Err(e) => panel.error_message = Some(e.to_string()),
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            DbObjectTab::Views => {
                let db_op = db.clone();
                let ns_op = ns.clone();
                let (_cancel, rx) = run_db_op(
                    &app_state,
                    conn_id,
                    "Loading views...",
                    Some(db),
                    RetryPolicy::ReconnectAndRetryOnce,
                    None,
                    move |session, _cancel| {
                        let d = db_op.clone();
                        let s = ns_op.clone();
                        async move { session.list_views_in_db(&d, &s).await }
                    },
                    cx,
                );
                cx.spawn(async move |this, cx| {
                    let (res, _) = rx.await.unwrap_or_else(|_| {
                        (
                            Err(rbeaver_core::CoreError::ConnectionFailed(
                                "Background object load was aborted".to_string(),
                            )),
                            std::time::Duration::ZERO,
                        )
                    });
                    let _ = this.update(cx, |panel, cx| {
                        panel.loading_tabs.remove(&tab);
                        match res {
                            Ok(rows) => panel.views = Some(rows),
                            Err(e) => panel.error_message = Some(e.to_string()),
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            DbObjectTab::Indexes => {
                let db_op = db.clone();
                let ns_op = ns.clone();
                let (_cancel, rx) = run_db_op(
                    &app_state,
                    conn_id,
                    "Loading indexes...",
                    Some(db),
                    RetryPolicy::ReconnectAndRetryOnce,
                    None,
                    move |session, _cancel| {
                        let d = db_op.clone();
                        let s = ns_op.clone();
                        async move { session.list_database_indexes_in_db(&d, &s).await }
                    },
                    cx,
                );
                cx.spawn(async move |this, cx| {
                    let (res, _) = rx.await.unwrap_or_else(|_| {
                        (
                            Err(rbeaver_core::CoreError::ConnectionFailed(
                                "Background object load was aborted".to_string(),
                            )),
                            std::time::Duration::ZERO,
                        )
                    });
                    let _ = this.update(cx, |panel, cx| {
                        panel.loading_tabs.remove(&tab);
                        match res {
                            Ok(rows) => panel.indexes = Some(rows),
                            Err(e) => panel.error_message = Some(e.to_string()),
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            DbObjectTab::Procedures => {
                let db_op = db.clone();
                let ns_op = ns.clone();
                let (_cancel, rx) = run_db_op(
                    &app_state,
                    conn_id,
                    "Loading routines...",
                    Some(db),
                    RetryPolicy::ReconnectAndRetryOnce,
                    None,
                    move |session, _cancel| {
                        let d = db_op.clone();
                        let s = ns_op.clone();
                        async move { session.list_routines_in_db(&d, &s).await }
                    },
                    cx,
                );
                cx.spawn(async move |this, cx| {
                    let (res, _) = rx.await.unwrap_or_else(|_| {
                        (
                            Err(rbeaver_core::CoreError::ConnectionFailed(
                                "Background object load was aborted".to_string(),
                            )),
                            std::time::Duration::ZERO,
                        )
                    });
                    let _ = this.update(cx, |panel, cx| {
                        panel.loading_tabs.remove(&tab);
                        match res {
                            Ok(rows) => panel.routines = Some(rows),
                            Err(e) => panel.error_message = Some(e.to_string()),
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            DbObjectTab::Sequences => {
                let db_op = db.clone();
                let ns_op = ns.clone();
                let (_cancel, rx) = run_db_op(
                    &app_state,
                    conn_id,
                    "Loading sequences...",
                    Some(db),
                    RetryPolicy::ReconnectAndRetryOnce,
                    None,
                    move |session, _cancel| {
                        let d = db_op.clone();
                        let s = ns_op.clone();
                        async move { session.list_sequences_in_db(&d, &s).await }
                    },
                    cx,
                );
                cx.spawn(async move |this, cx| {
                    let (res, _) = rx.await.unwrap_or_else(|_| {
                        (
                            Err(rbeaver_core::CoreError::ConnectionFailed(
                                "Background object load was aborted".to_string(),
                            )),
                            std::time::Duration::ZERO,
                        )
                    });
                    let _ = this.update(cx, |panel, cx| {
                        panel.loading_tabs.remove(&tab);
                        match res {
                            Ok(rows) => panel.sequences = Some(rows),
                            Err(e) => panel.error_message = Some(e.to_string()),
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            DbObjectTab::Triggers => {
                let db_op = db.clone();
                let ns_op = ns.clone();
                let (_cancel, rx) = run_db_op(
                    &app_state,
                    conn_id,
                    "Loading triggers...",
                    Some(db),
                    RetryPolicy::ReconnectAndRetryOnce,
                    None,
                    move |session, _cancel| {
                        let d = db_op.clone();
                        let s = ns_op.clone();
                        async move { session.list_triggers_in_db(&d, &s, None).await }
                    },
                    cx,
                );
                cx.spawn(async move |this, cx| {
                    let (res, _) = rx.await.unwrap_or_else(|_| {
                        (
                            Err(rbeaver_core::CoreError::ConnectionFailed(
                                "Background object load was aborted".to_string(),
                            )),
                            std::time::Duration::ZERO,
                        )
                    });
                    let _ = this.update(cx, |panel, cx| {
                        panel.loading_tabs.remove(&tab);
                        match res {
                            Ok(rows) => panel.triggers = Some(rows),
                            Err(e) => panel.error_message = Some(e.to_string()),
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            DbObjectTab::Events => {
                let db_op = db.clone();
                let (_cancel, rx) = run_db_op(
                    &app_state,
                    conn_id,
                    "Loading events...",
                    Some(db),
                    RetryPolicy::ReconnectAndRetryOnce,
                    None,
                    move |session, _cancel| {
                        let d = db_op.clone();
                        async move { session.list_events(&d).await }
                    },
                    cx,
                );
                cx.spawn(async move |this, cx| {
                    let (res, _) = rx.await.unwrap_or_else(|_| {
                        (
                            Err(rbeaver_core::CoreError::ConnectionFailed(
                                "Background object load was aborted".to_string(),
                            )),
                            std::time::Duration::ZERO,
                        )
                    });
                    let _ = this.update(cx, |panel, cx| {
                        panel.loading_tabs.remove(&tab);
                        match res {
                            Ok(rows) => panel.events = Some(rows),
                            Err(e) => panel.error_message = Some(e.to_string()),
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            DbObjectTab::Source => {
                let db_op = db.clone();
                let ns_op = ns.clone();
                let (_cancel, rx) = run_db_op(
                    &app_state,
                    conn_id,
                    "Loading DDL...",
                    Some(db),
                    RetryPolicy::ReconnectAndRetryOnce,
                    None,
                    move |session, _cancel| {
                        let d = db_op.clone();
                        let s = ns_op.clone();
                        async move { session.database_ddl_in_db(&d, &s).await }
                    },
                    cx,
                );
                cx.spawn_in(window, async move |this, cx| {
                    let (res, _) = rx.await.unwrap_or_else(|_| {
                        (
                            Err(rbeaver_core::CoreError::ConnectionFailed(
                                "Background object load was aborted".to_string(),
                            )),
                            std::time::Duration::ZERO,
                        )
                    });
                    let _ = this.update_in(cx, |panel, window, cx| {
                        panel.loading_tabs.remove(&tab);
                        match res {
                            Ok(ddl) => {
                                panel.source_ddl = Some(ddl.clone());
                                panel.source_editor.update(cx, |ed, cx| {
                                    ed.set_value(ddl, window, cx);
                                });
                            }
                            Err(e) => panel.error_message = Some(e.to_string()),
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
        }
    }

    fn open_table_detail(&self, table_name: String, cx: &mut Context<Self>) {
        self.app_state.update(cx, |state, cx| {
            state.request_open_object_viewer(
                self.connection_id,
                self.database.clone(),
                self.schema.clone(),
                Some(table_name),
                cx,
            );
        });
    }

    fn matches(&self, text: &str) -> bool {
        let needle = self.filter_text.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return true;
        }
        text.to_ascii_lowercase().contains(&needle)
    }

    fn render_vertical_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let tabs = DbObjectTab::tabs_for_engine(self.engine);

        v_flex()
            .w(px(154.0))
            .flex_shrink_0()
            .h_full()
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(border)
            .p(px(8.0))
            .gap(px(2.0))
            .children(tabs.into_iter().map(|tab| {
                let is_active = self.active_tab == tab;
                let id_str = format!("dbobj-tab-{}-{:?}", self.panel_id, tab);
                let count = match tab {
                    DbObjectTab::Tables => self.tables.as_ref().map(Vec::len),
                    DbObjectTab::Views => self.views.as_ref().map(Vec::len),
                    DbObjectTab::Indexes => self.indexes.as_ref().map(Vec::len),
                    DbObjectTab::Procedures => self.routines.as_ref().map(Vec::len),
                    DbObjectTab::Sequences => self.sequences.as_ref().map(Vec::len),
                    DbObjectTab::Triggers => self.triggers.as_ref().map(Vec::len),
                    DbObjectTab::Events => self.events.as_ref().map(Vec::len),
                    DbObjectTab::Source => None,
                };
                vertical_nav_item(
                    SharedString::from(id_str),
                    tab.icon(),
                    tab.label(),
                    count,
                    is_active,
                    theme,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.switch_tab(tab, window, cx);
                }))
            }))
    }

    fn render_tables_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let row_alt = theme.table_even;
        let sel_bg = theme.table_active;

        let rows: Vec<&TableInfo> = self
            .tables
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .filter(|t| {
                self.matches(&t.name)
                    || t.engine.as_deref().is_some_and(|e| self.matches(e))
                    || t.comment.as_deref().is_some_and(|c| self.matches(c))
            })
            .collect();

        if rows.is_empty() {
            return empty_hint("No tables found in this database.", muted);
        }

        v_flex()
            .size_full()
            .min_h_0()
            // Header
            .child(
                h_flex()
                    .h(px(28.0))
                    .px(px(10.0))
                    .gap(px(8.0))
                    .items_center()
                    .bg(row_alt)
                    .border_b_1()
                    .border_color(border)
                    .child(col_hdr("Table Name", Some(px(210.0)), muted))
                    .child(col_hdr("Engine", Some(px(88.0)), muted))
                    .child(col_hdr("Auto Increment", Some(px(108.0)), muted))
                    .child(col_hdr("Rows (est.)", Some(px(92.0)), muted))
                    .child(col_hdr("Data Size", Some(px(92.0)), muted))
                    .child(col_hdr("Collation", Some(px(155.0)), muted))
                    .child(col_hdr("Comment", None, muted)),
            )
            // Rows
            .child(
                v_flex()
                    .id(SharedString::from(format!("dbobj-tables-{}", self.panel_id)))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(rows.into_iter().enumerate().map(|(ix, tbl)| {
                        let is_sel = self.selected_row == Some(ix);
                        let tbl_name = tbl.name.clone();
                        let tbl_name_dbl = tbl.name.clone();
                        let engine_str = tbl.engine.as_deref().unwrap_or("—").to_string();
                        let ai_str = tbl
                            .auto_increment
                            .map(|v| v.to_string())
                            .unwrap_or_else(|| "—".to_string());
                        let rows_str = tbl
                            .row_estimate
                            .map(|v| v.to_string())
                            .unwrap_or_else(|| "—".to_string());
                        let size_str = tbl
                            .data_length
                            .map(format_bytes)
                            .unwrap_or_else(|| "—".to_string());
                        let coll_str = tbl.collation.as_deref().unwrap_or("—").to_string();
                        let comment_str = tbl.comment.as_deref().unwrap_or("").to_string();

                        h_flex()
                            .id(SharedString::from(format!(
                                "dbobj-tbl-row-{}-{ix}",
                                self.panel_id
                            )))
                            .h(px(26.0))
                            .px(px(10.0))
                            .gap(px(8.0))
                            .items_center()
                            .border_b_1()
                            .border_color(border.opacity(0.45))
                            .bg(if is_sel {
                                sel_bg
                            } else if ix % 2 == 1 {
                                row_alt.opacity(0.35)
                            } else {
                                transparent_black()
                            })
                            .hover(|s| s.bg(sel_bg.opacity(0.65)))
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                    this.selected_row = Some(ix);
                                    if ev.click_count >= 2 {
                                        this.open_table_detail(tbl_name_dbl.clone(), cx);
                                    }
                                    cx.notify();
                                }),
                            )
                            .child(
                                h_flex()
                                    .w(px(210.0))
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap(px(6.0))
                                    .overflow_hidden()
                                    .child(Icon::new(LucideIcon::Table).xsmall().text_color(muted))
                                    .child(Label::new(tbl_name).text_xs().font_medium().truncate()),
                            )
                            .child(cell_fixed(engine_str, px(88.0), muted))
                            .child(cell_fixed(ai_str, px(108.0), muted))
                            .child(cell_fixed(rows_str, px(92.0), muted))
                            .child(cell_fixed(size_str, px(92.0), muted))
                            .child(cell_fixed(coll_str, px(155.0), muted))
                            .child(cell_flex(comment_str, muted))
                    })),
            )
            .into_any_element()
    }

    fn render_views_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let row_alt = theme.table_even;
        let sel_bg = theme.table_active;

        let rows: Vec<&ViewInfo> = self
            .views
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .filter(|v| self.matches(&v.name))
            .collect();

        if rows.is_empty() {
            return empty_hint("No views found in this database.", muted);
        }

        let selected_def = self
            .selected_row
            .and_then(|ix| rows.get(ix))
            .and_then(|v| v.definition.clone());

        v_flex()
            .size_full()
            .min_h_0()
            .child(
                h_flex()
                    .h(px(28.0))
                    .px(px(10.0))
                    .gap(px(8.0))
                    .items_center()
                    .bg(row_alt)
                    .border_b_1()
                    .border_color(border)
                    .child(col_hdr("View Name", Some(px(240.0)), muted))
                    .child(col_hdr("Type", Some(px(120.0)), muted))
                    .child(col_hdr("Definition Preview", None, muted)),
            )
            .child(
                v_flex()
                    .id(SharedString::from(format!("dbobj-views-{}", self.panel_id)))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(rows.into_iter().enumerate().map(|(ix, view)| {
                        let is_sel = self.selected_row == Some(ix);
                        let kind_str = if view.is_materialized {
                            "Materialized View"
                        } else {
                            "View"
                        };
                        let preview = view
                            .definition
                            .as_deref()
                            .unwrap_or("—")
                            .replace('\n', " ");
                        h_flex()
                            .h(px(26.0))
                            .px(px(10.0))
                            .gap(px(8.0))
                            .items_center()
                            .border_b_1()
                            .border_color(border.opacity(0.45))
                            .bg(if is_sel { sel_bg } else { transparent_black() })
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.selected_row = Some(ix);
                                    cx.notify();
                                }),
                            )
                            .child(cell_fixed(view.name.clone(), px(240.0), theme.foreground))
                            .child(cell_fixed(kind_str.to_string(), px(120.0), muted))
                            .child(cell_flex(preview, muted))
                    })),
            )
            .children(selected_def.map(|def| definition_footer("View Definition", def, border, row_alt, muted)))
            .into_any_element()
    }

    fn render_indexes_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let row_alt = theme.sidebar;

        let rows: Vec<&IndexInfo> = self
            .indexes
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .filter(|i| self.matches(&i.name) || self.matches(&i.table_name))
            .collect();

        if rows.is_empty() {
            return empty_hint("No indexes found in this database.", muted);
        }

        v_flex()
            .size_full()
            .min_h_0()
            .child(
                h_flex()
                    .h(px(28.0))
                    .px(px(10.0))
                    .gap(px(8.0))
                    .items_center()
                    .bg(row_alt)
                    .border_b_1()
                    .border_color(border)
                    .child(col_hdr("Index Name", Some(px(200.0)), muted))
                    .child(col_hdr("Table", Some(px(170.0)), muted))
                    .child(col_hdr("Columns", Some(px(220.0)), muted))
                    .child(col_hdr("Unique", Some(px(70.0)), muted))
                    .child(col_hdr("Type", Some(px(90.0)), muted))
                    .child(col_hdr("Comment", None, muted)),
            )
            .child(
                v_flex()
                    .id(SharedString::from(format!("dbobj-idxs-{}", self.panel_id)))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(rows.into_iter().enumerate().map(|(ix, idx)| {
                        let tbl_for_dbl = idx.table_name.clone();
                        h_flex()
                            .h(px(26.0))
                            .px(px(10.0))
                            .gap(px(8.0))
                            .items_center()
                            .border_b_1()
                            .border_color(border.opacity(0.45))
                            .bg(if ix % 2 == 1 {
                                row_alt.opacity(0.35)
                            } else {
                                transparent_black()
                            })
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                    if ev.click_count >= 2 {
                                        this.open_table_detail(tbl_for_dbl.clone(), cx);
                                    }
                                }),
                            )
                            .child(cell_fixed(idx.name.clone(), px(200.0), theme.foreground))
                            .child(cell_fixed(idx.table_name.clone(), px(170.0), muted))
                            .child(cell_fixed(idx.columns.join(", "), px(220.0), muted))
                            .child(cell_fixed(
                                if idx.is_primary {
                                    "PK".to_string()
                                } else if idx.is_unique {
                                    "Yes".to_string()
                                } else {
                                    "No".to_string()
                                },
                                px(70.0),
                                muted,
                            ))
                            .child(cell_fixed(
                                idx.index_type.as_deref().unwrap_or("—").to_string(),
                                px(90.0),
                                muted,
                            ))
                            .child(cell_flex(
                                idx.comment.as_deref().unwrap_or("").to_string(),
                                muted,
                            ))
                    })),
            )
            .into_any_element()
    }

    fn render_procedures_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let row_alt = theme.table_even;
        let sel_bg = theme.table_active;

        let rows: Vec<&RoutineInfo> = self
            .routines
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .filter(|r| self.matches(&r.name))
            .collect();

        if rows.is_empty() {
            return empty_hint("No stored procedures or functions found.", muted);
        }

        let selected_def = self
            .selected_row
            .and_then(|ix| rows.get(ix))
            .and_then(|r| r.definition.clone());

        v_flex()
            .size_full()
            .min_h_0()
            .child(
                h_flex()
                    .h(px(28.0))
                    .px(px(10.0))
                    .gap(px(8.0))
                    .items_center()
                    .bg(row_alt)
                    .border_b_1()
                    .border_color(border)
                    .child(col_hdr("Name", Some(px(240.0)), muted))
                    .child(col_hdr("Kind", Some(px(110.0)), muted))
                    .child(col_hdr("Return Type", None, muted)),
            )
            .child(
                v_flex()
                    .id(SharedString::from(format!("dbobj-procs-{}", self.panel_id)))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(rows.into_iter().enumerate().map(|(ix, r)| {
                        let is_sel = self.selected_row == Some(ix);
                        let kind = match r.kind {
                            RoutineKind::Procedure => "PROCEDURE",
                            RoutineKind::Function => "FUNCTION",
                        };
                        h_flex()
                            .h(px(26.0))
                            .px(px(10.0))
                            .gap(px(8.0))
                            .items_center()
                            .border_b_1()
                            .border_color(border.opacity(0.45))
                            .bg(if is_sel { sel_bg } else { transparent_black() })
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.selected_row = Some(ix);
                                    cx.notify();
                                }),
                            )
                            .child(cell_fixed(r.name.clone(), px(240.0), theme.foreground))
                            .child(cell_fixed(kind.to_string(), px(110.0), muted))
                            .child(cell_flex(
                                r.return_type.as_deref().unwrap_or("—").to_string(),
                                muted,
                            ))
                    })),
            )
            .children(selected_def.map(|def| definition_footer("Routine Source", def, border, row_alt, muted)))
            .into_any_element()
    }

    fn render_sequences_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let row_alt = theme.sidebar;

        let rows: Vec<&SequenceInfo> = self
            .sequences
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .filter(|s| self.matches(&s.name))
            .collect();

        if rows.is_empty() {
            return empty_hint("No sequences found in this database.", muted);
        }

        v_flex()
            .size_full()
            .min_h_0()
            .child(
                h_flex()
                    .h(px(28.0))
                    .px(px(10.0))
                    .gap(px(8.0))
                    .items_center()
                    .bg(row_alt)
                    .border_b_1()
                    .border_color(border)
                    .child(col_hdr("Sequence Name", Some(px(240.0)), muted))
                    .child(col_hdr("Start", Some(px(95.0)), muted))
                    .child(col_hdr("Increment", Some(px(95.0)), muted))
                    .child(col_hdr("Current", Some(px(110.0)), muted))
                    .child(col_hdr("Min / Max", None, muted)),
            )
            .child(
                v_flex()
                    .id(SharedString::from(format!("dbobj-seqs-{}", self.panel_id)))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(rows.into_iter().map(|s| {
                        let opt = |v: Option<i64>| {
                            v.map(|n| n.to_string()).unwrap_or_else(|| "—".to_string())
                        };
                        let minmax = format!("{} .. {}", opt(s.min_value), opt(s.max_value));
                        h_flex()
                            .h(px(26.0))
                            .px(px(10.0))
                            .gap(px(8.0))
                            .items_center()
                            .border_b_1()
                            .border_color(border.opacity(0.45))
                            .child(cell_fixed(s.name.clone(), px(240.0), theme.foreground))
                            .child(cell_fixed(opt(s.start_value), px(95.0), muted))
                            .child(cell_fixed(opt(s.increment_by), px(95.0), muted))
                            .child(cell_fixed(opt(s.current_value), px(110.0), muted))
                            .child(cell_flex(minmax, muted))
                    })),
            )
            .into_any_element()
    }

    fn render_triggers_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let row_alt = theme.table_even;
        let sel_bg = theme.table_active;

        let rows: Vec<&TriggerInfo> = self
            .triggers
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .filter(|t| self.matches(&t.name) || self.matches(&t.table_name))
            .collect();

        if rows.is_empty() {
            return empty_hint("No triggers found in this database.", muted);
        }

        let selected_def = self
            .selected_row
            .and_then(|ix| rows.get(ix))
            .and_then(|t| t.definition.clone());

        v_flex()
            .size_full()
            .min_h_0()
            .child(
                h_flex()
                    .h(px(28.0))
                    .px(px(10.0))
                    .gap(px(8.0))
                    .items_center()
                    .bg(row_alt)
                    .border_b_1()
                    .border_color(border)
                    .child(col_hdr("Trigger Name", Some(px(220.0)), muted))
                    .child(col_hdr("Table", Some(px(180.0)), muted))
                    .child(col_hdr("Timing", Some(px(90.0)), muted))
                    .child(col_hdr("Event", None, muted)),
            )
            .child(
                v_flex()
                    .id(SharedString::from(format!("dbobj-trigs-{}", self.panel_id)))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(rows.into_iter().enumerate().map(|(ix, t)| {
                        let is_sel = self.selected_row == Some(ix);
                        h_flex()
                            .h(px(26.0))
                            .px(px(10.0))
                            .gap(px(8.0))
                            .items_center()
                            .border_b_1()
                            .border_color(border.opacity(0.45))
                            .bg(if is_sel { sel_bg } else { transparent_black() })
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.selected_row = Some(ix);
                                    cx.notify();
                                }),
                            )
                            .child(cell_fixed(t.name.clone(), px(220.0), theme.foreground))
                            .child(cell_fixed(t.table_name.clone(), px(180.0), muted))
                            .child(cell_fixed(t.timing.clone(), px(90.0), muted))
                            .child(cell_flex(t.event.clone(), muted))
                    })),
            )
            .children(selected_def.map(|def| definition_footer("Trigger Definition", def, border, row_alt, muted)))
            .into_any_element()
    }

    fn render_events_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let row_alt = theme.table_even;
        let sel_bg = theme.table_active;

        let rows: Vec<&EventInfo> = self
            .events
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .filter(|e| self.matches(&e.name))
            .collect();

        if rows.is_empty() {
            return empty_hint("No scheduled events found in this database.", muted);
        }

        let selected_def = self
            .selected_row
            .and_then(|ix| rows.get(ix))
            .and_then(|e| e.definition.clone());

        v_flex()
            .size_full()
            .min_h_0()
            .child(
                h_flex()
                    .h(px(28.0))
                    .px(px(10.0))
                    .gap(px(8.0))
                    .items_center()
                    .bg(row_alt)
                    .border_b_1()
                    .border_color(border)
                    .child(col_hdr("Event Name", Some(px(220.0)), muted))
                    .child(col_hdr("Status", Some(px(110.0)), muted))
                    .child(col_hdr("Schedule", None, muted)),
            )
            .child(
                v_flex()
                    .id(SharedString::from(format!("dbobj-evts-{}", self.panel_id)))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(rows.into_iter().enumerate().map(|(ix, e)| {
                        let is_sel = self.selected_row == Some(ix);
                        h_flex()
                            .h(px(26.0))
                            .px(px(10.0))
                            .gap(px(8.0))
                            .items_center()
                            .border_b_1()
                            .border_color(border.opacity(0.45))
                            .bg(if is_sel { sel_bg } else { transparent_black() })
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.selected_row = Some(ix);
                                    cx.notify();
                                }),
                            )
                            .child(cell_fixed(e.name.clone(), px(220.0), theme.foreground))
                            .child(cell_fixed(
                                e.status.as_deref().unwrap_or("—").to_string(),
                                px(110.0),
                                muted,
                            ))
                            .child(cell_flex(
                                e.schedule.as_deref().unwrap_or("—").to_string(),
                                muted,
                            ))
                    })),
            )
            .children(selected_def.map(|def| definition_footer("Event Definition", def, border, row_alt, muted)))
            .into_any_element()
    }

    fn render_source_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let border = cx.theme().border;
        v_flex()
            .size_full()
            .p(px(10.0))
            .gap(px(8.0))
            .child(
                h_flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        Button::new("dbobj-copy-ddl")
                            .xsmall()
                            .outline()
                            .icon(Icon::new(LucideIcon::Copy).xsmall())
                            .label(if self.source_copied { "Copied!" } else { "Copy DDL" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(ddl) = &this.source_ddl {
                                    cx.write_to_clipboard(ClipboardItem::new_string(ddl.clone()));
                                    this.source_copied = true;
                                    cx.notify();
                                }
                            })),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(border)
                    .overflow_hidden()
                    .child(Editor::new(&self.source_editor).bordered(false).h_full()),
            )
            .into_any_element()
    }

    fn active_item_count(&self) -> Option<usize> {
        match self.active_tab {
            DbObjectTab::Tables => self.tables.as_ref().map(Vec::len),
            DbObjectTab::Views => self.views.as_ref().map(Vec::len),
            DbObjectTab::Indexes => self.indexes.as_ref().map(Vec::len),
            DbObjectTab::Procedures => self.routines.as_ref().map(Vec::len),
            DbObjectTab::Sequences => self.sequences.as_ref().map(Vec::len),
            DbObjectTab::Triggers => self.triggers.as_ref().map(Vec::len),
            DbObjectTab::Events => self.events.as_ref().map(Vec::len),
            DbObjectTab::Source => None,
        }
    }
}

impl Render for DatabaseObjectViewerPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let bg = theme.background;
        let border = theme.border;
        let muted = theme.muted_foreground;
        let danger = UiTokens::danger_red(theme);
        let is_loading = self.loading_tabs.contains(&self.active_tab);
        let count_label = self
            .active_item_count()
            .map(|n| format!("{n} item(s)"))
            .unwrap_or_default();

        let selected_table_to_open: Option<String> = if self.active_tab == DbObjectTab::Tables {
            let filtered: Vec<&TableInfo> = self
                .tables
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .filter(|t| {
                    self.matches(&t.name)
                        || t.engine.as_deref().is_some_and(|e| self.matches(e))
                        || t.comment.as_deref().is_some_and(|c| self.matches(c))
                })
                .collect();
            self.selected_row
                .and_then(|ix| filtered.get(ix))
                .map(|t| t.name.clone())
        } else {
            None
        };

        let body: AnyElement = if is_loading {
            h_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap(px(8.0))
                .child(Spinner::new().small())
                .child(
                    Label::new(format!("Loading {}...", self.active_tab.label()))
                        .text_sm()
                        .text_color(muted),
                )
                .into_any_element()
        } else if let Some(err) = &self.error_message {
            h_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap(px(8.0))
                .p(px(16.0))
                .child(Icon::new(LucideIcon::CircleAlert).small().text_color(danger))
                .child(Label::new(err.clone()).text_sm().text_color(danger))
                .into_any_element()
        } else {
            match self.active_tab {
                DbObjectTab::Tables => self.render_tables_body(cx),
                DbObjectTab::Views => self.render_views_body(cx),
                DbObjectTab::Indexes => self.render_indexes_body(cx),
                DbObjectTab::Procedures => self.render_procedures_body(cx),
                DbObjectTab::Sequences => self.render_sequences_body(cx),
                DbObjectTab::Triggers => self.render_triggers_body(cx),
                DbObjectTab::Events => self.render_events_body(cx),
                DbObjectTab::Source => self.render_source_body(cx),
            }
        };

        h_flex()
            .size_full()
            .bg(bg)
            .child(self.render_vertical_tabs(cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    // Top action bar
                    .child(
                        h_flex()
                            .h(px(36.0))
                            .px(px(10.0))
                            .gap(px(8.0))
                            .items_center()
                            .border_b_1()
                            .border_color(border)
                            .child(
                                Label::new(format!(
                                    "{} — {}",
                                    self.database,
                                    self.active_tab.label()
                                ))
                                .text_xs()
                                .font_semibold(),
                            )
                            .children((!count_label.is_empty()).then(|| {
                                Label::new(count_label).text_xs().text_color(muted)
                            }))
                            .children((self.active_tab != DbObjectTab::Source).then(|| {
                                div().w(px(240.0)).ml(px(8.0)).child(
                                    Input::new(&self.filter_input)
                                        .xsmall()
                                        .cleanable(true)
                                        .prefix(
                                            Icon::new(LucideIcon::Search)
                                                .xsmall()
                                                .text_color(muted),
                                        ),
                                )
                            }))
                            .child(
                                h_flex()
                                    .ml_auto()
                                    .items_center()
                                    .gap(px(6.0))
                                    .children(selected_table_to_open.map(|tbl| {
                                        Button::new("dbobj-open-table")
                                            .xsmall()
                                            .primary()
                                            .icon(Icon::new(LucideIcon::Table).xsmall())
                                            .label("Open Table")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.open_table_detail(tbl.clone(), cx);
                                            }))
                                    }))
                                    .child(
                                        Button::new("dbobj-refresh")
                                            .xsmall()
                                            .ghost()
                                            .icon(Icon::new(LucideIcon::RefreshCw).xsmall())
                                            .label("Refresh")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                let tab = this.active_tab;
                                                this.load_tab(tab, window, cx);
                                            })),
                                    ),
                            ),
                    )
                    // Main content area
                    .child(div().flex_1().min_h_0().size_full().child(body)),
            )
    }
}

fn empty_hint(msg: &'static str, muted: Hsla) -> AnyElement {
    h_flex()
        .size_full()
        .items_center()
        .justify_center()
        .p(px(24.0))
        .child(Label::new(msg).text_sm().text_color(muted))
        .into_any_element()
}

fn definition_footer(
    title: &'static str,
    def: String,
    border: Hsla,
    bg: Hsla,
    muted: Hsla,
) -> AnyElement {
    v_flex()
        .h(px(130.0))
        .flex_shrink_0()
        .border_t_1()
        .border_color(border)
        .bg(bg)
        .p(px(8.0))
        .gap(px(4.0))
        .child(Label::new(title).text_xs().font_semibold().text_color(muted))
        .child(
            div()
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .child(Label::new(def).text_xs()),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::DbObjectTab;
    use rbeaver_core::EngineKind;

    #[test]
    fn object_tabs_match_engine_capabilities() {
        let mysql_tabs = DbObjectTab::tabs_for_engine(EngineKind::MySql);
        assert!(mysql_tabs.contains(&DbObjectTab::Tables));
        assert!(mysql_tabs.contains(&DbObjectTab::Events));
        assert!(!mysql_tabs.contains(&DbObjectTab::Sequences));
        assert!(mysql_tabs.contains(&DbObjectTab::Source));

        let maria_tabs = DbObjectTab::tabs_for_engine(EngineKind::MariaDb);
        assert!(maria_tabs.contains(&DbObjectTab::Sequences));
        assert!(maria_tabs.contains(&DbObjectTab::Events));

        let pg_tabs = DbObjectTab::tabs_for_engine(EngineKind::PostgreSql);
        assert!(pg_tabs.contains(&DbObjectTab::Sequences));
        assert!(!pg_tabs.contains(&DbObjectTab::Events));
        assert!(pg_tabs.contains(&DbObjectTab::Source));
    }
}
